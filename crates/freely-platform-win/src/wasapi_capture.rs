use crate::wasapi_loopback::LoopbackActivationConfig;
#[cfg(target_os = "windows")]
use crate::wasapi_loopback::ParentProcessExclusion;
use freely_audio::{AudioCaptureError, AudioIngress};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

#[cfg(target_os = "windows")]
mod microphone_endpoint;

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub struct WinAudioDevice {
    pub id: String,
    pub name: String,
}

/// Active Windows WASAPI capture handle (microphone OR process-tree loopback).
pub struct WasapiCaptureStream {
    stop_flag: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl WasapiCaptureStream {
    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }

    #[cfg(not(target_os = "windows"))]
    pub fn start_microphone(
        _device_id: Option<&str>,
        _ingress: Arc<AudioIngress>,
    ) -> Result<Self, AudioCaptureError> {
        Err(AudioCaptureError::Configuration(
            "WASAPI microphone capture is only available on Windows".to_string(),
        ))
    }

    #[cfg(not(target_os = "windows"))]
    pub fn start_process_loopback(
        _config: LoopbackActivationConfig,
        _ingress: Arc<AudioIngress>,
    ) -> Result<Self, AudioCaptureError> {
        Err(AudioCaptureError::Configuration(
            "WASAPI process loopback is only available on Windows".to_string(),
        ))
    }

    #[cfg(target_os = "windows")]
    pub fn start_microphone(
        device_id: Option<&str>,
        ingress: Arc<AudioIngress>,
    ) -> Result<Self, AudioCaptureError> {
        let wanted = device_id.map(str::to_string);
        Self::start_worker("freely-wasapi-mic", ingress, move |ingress, stop, ready| {
            native::run_mic_capture(wanted.as_deref(), ingress, stop, ready)
        })
    }

    #[cfg(target_os = "windows")]
    pub fn start_process_loopback(
        config: LoopbackActivationConfig,
        ingress: Arc<AudioIngress>,
    ) -> Result<Self, AudioCaptureError> {
        Self::start_loopback_worker(config, None, ingress)
    }

    /// Captures explicitly authorized system audio outside the authenticated
    /// parent tree. This scope becomes invalid if the parent exits.
    #[cfg(target_os = "windows")]
    pub fn start_all_system_excluding_parent(
        parent: ParentProcessExclusion,
        ingress: Arc<AudioIngress>,
    ) -> Result<Self, AudioCaptureError> {
        Self::start_loopback_worker(parent.activation_config(), Some(parent), ingress)
    }

    #[cfg(target_os = "windows")]
    fn start_loopback_worker(
        config: LoopbackActivationConfig,
        parent: Option<ParentProcessExclusion>,
        ingress: Arc<AudioIngress>,
    ) -> Result<Self, AudioCaptureError> {
        Self::start_worker(
            "freely-wasapi-loopback",
            ingress,
            move |ingress, stop, ready| {
                native::run_loopback_capture(config, parent, ingress, stop, ready)
            },
        )
    }

    #[cfg(target_os = "windows")]
    fn start_worker(
        name: &str,
        ingress: Arc<AudioIngress>,
        run: impl FnOnce(
                &AudioIngress,
                &AtomicBool,
                &mut native::CaptureReady,
            ) -> Result<(), AudioCaptureError>
            + Send
            + 'static,
    ) -> Result<Self, AudioCaptureError> {
        let (notify, ready) = std::sync::mpsc::sync_channel(1);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&stop_flag);
        let handle = std::thread::Builder::new()
            .name(name.to_string())
            .spawn(move || {
                let mut startup = Some(notify);
                if let Err(error) = run(&ingress, &stop, &mut startup) {
                    if let Some(sender) = startup {
                        let _ = sender.send(Err(error));
                    } else {
                        ingress.fail(&error.to_string());
                    }
                }
            })
            .map_err(|e| AudioCaptureError::Configuration(e.to_string()))?;
        let stream = Self {
            stop_flag,
            worker: Some(handle),
        };
        ready.recv().map_err(|_| {
            AudioCaptureError::Configuration("WASAPI worker exited during startup".into())
        })??;
        Ok(stream)
    }
}

impl Drop for WasapiCaptureStream {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

#[cfg(target_os = "windows")]
mod native {
    use super::microphone_endpoint::MicrophoneEndpoint;
    use super::*;
    use crate::wasapi_loopback::{
        native::activate_process_loopback, ProcessLoopbackMode, WasapiLoopbackError,
    };
    use freely_audio::{
        mixdown_f32_interleaved, mixdown_i16_interleaved, mixdown_i32_interleaved,
        monotonic_uptime_seconds,
    };
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::Path;
    use std::ptr::NonNull;
    use std::sync::mpsc::SyncSender;
    use std::time::{Duration, Instant};
    use windows::core::{Error, Interface, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{E_ACCESSDENIED, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::Media::Audio::{
        eCapture, eConsole, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, IMMEndpoint,
        MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT,
        AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
        AUDCLNT_STREAMFLAGS_LOOPBACK, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
    };
    use windows::Win32::Media::KernelStreaming::KSDATAFORMAT_SUBTYPE_PCM;
    use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_MULTITHREADED,
    };
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    use windows::Win32::System::Threading::{
        CreateEventW, OpenProcess, QueryFullProcessImageNameW, WaitForSingleObject,
        PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    };

    const WAVE_FORMAT_PCM: u16 = 1;
    const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
    const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
    const CLIENT_HEALTH_INTERVAL: Duration = Duration::from_millis(500);

    pub(super) type CaptureReady = Option<SyncSender<Result<(), AudioCaptureError>>>;

    pub fn run_mic_capture(
        device_id: Option<&str>,
        ingress: &AudioIngress,
        stop: &AtomicBool,
        ready: &mut CaptureReady,
    ) -> Result<(), AudioCaptureError> {
        let _apartment = ComApartment::initialize()?;
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .map_err(|error| capture_error("device discovery", error))?;
            let device = match device_id {
                None => enumerator.GetDefaultAudioEndpoint(eCapture, eConsole),
                Some(id) if !id.contains('\0') => {
                    let wide: Vec<u16> = id.encode_utf16().chain([0]).collect();
                    enumerator.GetDevice(PCWSTR(wide.as_ptr()))
                }
                Some(_) => return Err(AudioCaptureError::NoDevice),
            }
            .map_err(|error| {
                if error.code() == E_ACCESSDENIED {
                    AudioCaptureError::Denied
                } else {
                    AudioCaptureError::NoDevice
                }
            })?;
            let endpoint: IMMEndpoint = device.cast().map_err(|_| AudioCaptureError::NoDevice)?;
            if endpoint
                .GetDataFlow()
                .map_err(|_| AudioCaptureError::NoDevice)?
                != eCapture
            {
                return Err(AudioCaptureError::NoDevice);
            }
            let watch = MicrophoneEndpoint::watch(&enumerator, &device, device_id.is_none())?;
            let client: IAudioClient = device
                .Activate(CLSCTX_ALL, None)
                .map_err(|error| capture_error("microphone activation", error))?;
            let wave_format = device_mix_format(&client)?;
            let format = AudioFormat::read(wave_format.0.as_ptr())?;
            initialize_stream(&client, wave_format.0.as_ptr(), 0)?;
            drop(wave_format);
            capture_packets(&client, format, None, Some(&watch), ingress, stop, ready)
        }
    }

    pub fn run_loopback_capture(
        config: LoopbackActivationConfig,
        parent: Option<ParentProcessExclusion>,
        ingress: &AudioIngress,
        stop: &AtomicBool,
        ready: &mut CaptureReady,
    ) -> Result<(), AudioCaptureError> {
        let _apartment = ComApartment::initialize()?;
        unsafe {
            let application = match config.mode {
                ProcessLoopbackMode::IncludeTargetProcessTree => Some(open_target(&config)?),
                ProcessLoopbackMode::ExcludeTargetProcessTree => None,
            };
            let target = parent
                .as_ref()
                .map(ParentProcessExclusion::handle)
                .or(application.as_ref());
            check_target(target)?;
            let client = activate_process_loopback(&config, parent.as_ref(), || {
                !stop.load(Ordering::Acquire) && ingress.is_accepting()
            })
            .map_err(|error| match error {
                WasapiLoopbackError::InvalidScope => AudioCaptureError::NoApplication,
                WasapiLoopbackError::HResult(code) if code == E_ACCESSDENIED.0 as u32 => {
                    AudioCaptureError::Denied
                }
                _ => AudioCaptureError::Configuration(error.to_string()),
            })?;
            check_target(target)?;
            // The process loopback endpoint has no physical device mix format. Windows converts
            // to the PCM format requested by the application.
            let wave_format = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM,
                nChannels: 2,
                nSamplesPerSec: 44_100,
                nAvgBytesPerSec: 176_400,
                nBlockAlign: 4,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            let format = AudioFormat::read(&wave_format)?;
            initialize_stream(
                &client,
                &wave_format,
                AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
            )?;
            capture_packets(&client, format, target, None, ingress, stop, ready)
        }
    }

    unsafe fn initialize_stream(
        client: &IAudioClient,
        format: *const WAVEFORMATEX,
        flags: u32,
    ) -> Result<(), AudioCaptureError> {
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                0,
                0,
                format,
                None,
            )
            .map_err(|error| capture_error("initialization", error))
    }

    unsafe fn capture_packets(
        client: &IAudioClient,
        format: AudioFormat,
        target: Option<&OwnedHandle>,
        microphone: Option<&MicrophoneEndpoint<'_>>,
        ingress: &AudioIngress,
        stop: &AtomicBool,
        ready: &mut CaptureReady,
    ) -> Result<(), AudioCaptureError> {
        let event = CreateEventW(None, false, false, PCWSTR::null())
            .map_err(|error| capture_error("capture event", error))?;
        let _event = OwnedHandle::from_raw_handle(event.0);
        client
            .SetEventHandle(event)
            .map_err(|error| capture_error("capture event", error))?;
        let frames = client
            .GetBufferSize()
            .map_err(|error| capture_error("buffer size", error))?;
        if frames == 0 || frames as f64 > format.sample_rate * 2.0 {
            return Err(AudioCaptureError::InvalidFormat);
        }
        let mut mono = vec![0.0f32; frames as usize];
        let capture: IAudioCaptureClient = client
            .GetService()
            .map_err(|error| capture_error("capture service", error))?;
        let mut clock = CaptureClock::new()?;
        check_target(target)?;
        if let Some(microphone) = microphone {
            microphone.check()?;
        }
        if stop.load(Ordering::Acquire) || !ingress.is_accepting() {
            return Err(AudioCaptureError::Configuration(
                "Audio capture was stopped during startup".into(),
            ));
        }
        client
            .Start()
            .map_err(|error| capture_error("start", error))?;
        let _started = StartedClient(client);
        check_target(target)?;
        if let Some(microphone) = microphone {
            microphone.check()?;
        }
        if stop.load(Ordering::Acquire) || !ingress.is_accepting() {
            return Err(AudioCaptureError::Configuration(
                "Audio capture was stopped during startup".into(),
            ));
        }
        if let Some(sender) = ready.take() {
            if sender.send(Ok(())).is_err() {
                return Ok(());
            }
        }
        let mut last_packet_poll = Instant::now();
        while !stop.load(Ordering::Acquire) && ingress.is_accepting() {
            check_target(target)?;
            if let Some(microphone) = microphone {
                microphone.check()?;
            }
            match WaitForSingleObject(event, 20) {
                WAIT_TIMEOUT if last_packet_poll.elapsed() < CLIENT_HEALTH_INTERVAL => continue,
                // When the audio service goes away both loopback and microphone
                // clients can stop signalling. A quiet valid client reports zero.
                WAIT_TIMEOUT | WAIT_OBJECT_0 => {}
                _ => return Err(capture_error("event wait", Error::from_thread())),
            }
            last_packet_poll = Instant::now();
            while !stop.load(Ordering::Acquire)
                && ingress.is_accepting()
                && capture
                    .GetNextPacketSize()
                    .map_err(|error| capture_error("get packet size", error))?
                    != 0
            {
                check_target(target)?;
                let mut data = std::ptr::null_mut();
                let mut frames = 0;
                let mut flags = 0;
                let mut qpc = 0;
                capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc))
                    .map_err(|error| capture_error("get packet", error))?;
                let packet = mono
                    .get_mut(..frames as usize)
                    .ok_or(AudioCaptureError::InvalidFormat);
                let copied = match packet {
                    Ok(packet) => format.mix_packet(data, flags, packet),
                    Err(error) => Err(error),
                };
                capture
                    .ReleaseBuffer(frames)
                    .map_err(|error| capture_error("release packet", error))?;
                copied?;
                if let Some(microphone) = microphone {
                    microphone.check()?;
                }
                if frames > 0 {
                    let timestamp =
                        clock.packet_start(qpc, flags, frames as f64 / format.sample_rate);
                    check_target(target)?;
                    ingress.offer(&mono[..frames as usize], format.sample_rate, timestamp);
                }
            }
        }
        Ok(())
    }

    fn check_target(target: Option<&OwnedHandle>) -> Result<(), AudioCaptureError> {
        if let Some(target) = target {
            // The handle keeps the process identity alive across PID reuse.
            let status = unsafe { WaitForSingleObject(HANDLE(target.as_raw_handle()), 0) };
            if status != WAIT_TIMEOUT {
                return Err(AudioCaptureError::NoApplication);
            }
        }
        Ok(())
    }

    unsafe fn open_target(
        config: &LoopbackActivationConfig,
    ) -> Result<OwnedHandle, AudioCaptureError> {
        let expected = config
            .expected_image
            .as_ref()
            .ok_or(AudioCaptureError::NoApplication)?;
        let raw = OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            config.target_pid,
        )
        .map_err(|_| AudioCaptureError::NoApplication)?;
        let handle = OwnedHandle::from_raw_handle(raw.0);
        let mut buffer = vec![0; 32_768];
        let mut length = buffer.len() as u32;
        QueryFullProcessImageNameW(
            raw,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        )
        .map_err(|_| AudioCaptureError::NoApplication)?;
        let image = OsString::from_wide(&buffer[..length as usize]);
        if !expected.matches(Path::new(&image)) {
            return Err(AudioCaptureError::NoApplication);
        }
        Ok(handle)
    }

    pub(super) fn capture_error(operation: &str, error: Error) -> AudioCaptureError {
        if error.code() == E_ACCESSDENIED {
            AudioCaptureError::Denied
        } else {
            AudioCaptureError::Configuration(format!(
                "WASAPI {operation}: 0x{:08x}",
                error.code().0 as u32
            ))
        }
    }

    struct ComApartment;

    impl ComApartment {
        fn initialize() -> Result<Self, AudioCaptureError> {
            unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
                .ok()
                .map_err(|error| capture_error("COM initialization", error))?;
            Ok(Self)
        }
    }

    impl Drop for ComApartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    struct DeviceMixFormat(NonNull<WAVEFORMATEX>);

    unsafe fn device_mix_format(
        client: &IAudioClient,
    ) -> Result<DeviceMixFormat, AudioCaptureError> {
        let ptr = client
            .GetMixFormat()
            .map_err(|error| capture_error("microphone format", error))?;
        NonNull::new(ptr)
            .map(DeviceMixFormat)
            .ok_or(AudioCaptureError::InvalidFormat)
    }

    impl Drop for DeviceMixFormat {
        fn drop(&mut self) {
            unsafe { CoTaskMemFree(Some(self.0.as_ptr().cast())) };
        }
    }

    struct StartedClient<'a>(&'a IAudioClient);

    impl Drop for StartedClient<'_> {
        fn drop(&mut self) {
            let _ = unsafe { self.0.Stop() };
        }
    }

    struct CaptureClock {
        offset: f64,
        next: Option<f64>,
    }

    impl CaptureClock {
        fn new() -> Result<Self, AudioCaptureError> {
            let mut frequency = 0;
            let mut count = 0;
            unsafe {
                QueryPerformanceFrequency(&mut frequency)
                    .and_then(|_| QueryPerformanceCounter(&mut count))
                    .map_err(|error| capture_error("capture clock", error))?;
            }
            Ok(Self {
                offset: monotonic_uptime_seconds() - count as f64 / frequency as f64,
                next: None,
            })
        }

        fn packet_start(&mut self, qpc: u64, flags: u32, duration: f64) -> f64 {
            let timestamp = if qpc != 0 && flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0
            {
                self.offset + qpc as f64 * 1e-7
            } else if flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 == 0 {
                self.next
                    .unwrap_or_else(|| monotonic_uptime_seconds() - duration)
            } else {
                monotonic_uptime_seconds() - duration
            };
            self.next = Some(timestamp + duration);
            timestamp
        }
    }

    enum SampleFormat {
        Float32,
        Pcm16,
        Pcm32,
    }

    struct AudioFormat {
        sample: SampleFormat,
        channels: usize,
        sample_rate: f64,
    }

    impl AudioFormat {
        unsafe fn read(format: *const WAVEFORMATEX) -> Result<Self, AudioCaptureError> {
            let wave = *format;
            let tag = if wave.wFormatTag == WAVE_FORMAT_EXTENSIBLE {
                if (wave.cbSize as usize)
                    < std::mem::size_of::<WAVEFORMATEXTENSIBLE>()
                        - std::mem::size_of::<WAVEFORMATEX>()
                {
                    return Err(AudioCaptureError::InvalidFormat);
                }
                let subtype = (*format.cast::<WAVEFORMATEXTENSIBLE>()).SubFormat;
                match subtype {
                    KSDATAFORMAT_SUBTYPE_IEEE_FLOAT => WAVE_FORMAT_IEEE_FLOAT,
                    KSDATAFORMAT_SUBTYPE_PCM => WAVE_FORMAT_PCM,
                    _ => return Err(AudioCaptureError::InvalidFormat),
                }
            } else {
                wave.wFormatTag
            };
            let sample = match (tag, wave.wBitsPerSample) {
                (WAVE_FORMAT_IEEE_FLOAT, 32) => SampleFormat::Float32,
                (WAVE_FORMAT_PCM, 16) => SampleFormat::Pcm16,
                (WAVE_FORMAT_PCM, 32) => SampleFormat::Pcm32,
                _ => return Err(AudioCaptureError::InvalidFormat),
            };
            let channels = wave.nChannels as usize;
            let sample_rate = wave.nSamplesPerSec as f64;
            if channels == 0
                || wave.nBlockAlign as usize != channels * (wave.wBitsPerSample as usize / 8)
                || !(8_000.0..=384_000.0).contains(&sample_rate)
            {
                return Err(AudioCaptureError::InvalidFormat);
            }
            Ok(Self {
                sample,
                channels,
                sample_rate,
            })
        }

        unsafe fn mix_packet(
            &self,
            data: *const u8,
            flags: u32,
            mono: &mut [f32],
        ) -> Result<(), AudioCaptureError> {
            if mono.is_empty() || flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                mono.fill(0.0);
                return Ok(());
            }
            if data.is_null() {
                return Err(AudioCaptureError::InvalidFormat);
            }
            let sample_count = mono.len() * self.channels;
            match self.sample {
                SampleFormat::Float32 => mixdown_f32_interleaved(
                    std::slice::from_raw_parts(data.cast(), sample_count),
                    self.channels,
                    mono,
                ),
                SampleFormat::Pcm16 => mixdown_i16_interleaved(
                    std::slice::from_raw_parts(data.cast(), sample_count),
                    self.channels,
                    mono,
                ),
                SampleFormat::Pcm32 => mixdown_i32_interleaved(
                    std::slice::from_raw_parts(data.cast(), sample_count),
                    self.channels,
                    mono,
                ),
            }
            Ok(())
        }
    }
}
