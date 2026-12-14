use super::*;
use freely_platform_win::wasapi_capture::process_image;
use std::f64::consts::TAU;
use std::fs;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use tokio::time::{sleep, Instant};
use windows::core::PCWSTR;
use windows::Win32::Media::Audio::{
    eMultimedia, eRender, PlaySoundW, SND_ASYNC, SND_FILENAME, SND_FLAGS, SND_LOOP, SND_NODEFAULT,
};
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE_ACTIVE};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};

const SAMPLE_RATE: u32 = 44_100;
const SELECTED_HZ: f64 = 440.0;
const OTHER_HZ: f64 = 996.0;
const TONE_TEST: &str = "windows_app::capture::application_loopback_tests::render_tone_fixture";
const WAV_ENV: &str = "FREELY_TEST_WASAPI_TONE_FILE";
const HELPER_NAME: &str = "freely-tone-probe.exe";

#[test]
#[ignore = "child of the explicit application loopback test"]
fn render_tone_fixture() {
    let wav = std::env::var_os(WAV_ENV).expect("expected the parent test's synthetic WAV");
    let wide: Vec<_> = wav.encode_wide().chain(std::iter::once(0)).collect();
    assert!(
        unsafe {
            PlaySoundW(
                PCWSTR(wide.as_ptr()),
                None,
                SND_FILENAME | SND_ASYNC | SND_LOOP | SND_NODEFAULT,
            )
        }
        .as_bool(),
        "synthetic WAV playback could not start on the default render endpoint"
    );
    // Closing the parent's pipe stops the helper even if the parent exits without cleanup.
    io::copy(&mut io::stdin().lock(), &mut io::sink()).expect("wait for parent");
    let _ = unsafe { PlaySoundW(PCWSTR::null(), None, SND_FLAGS(0)) };
}

struct ToneProcess(Child);

impl ToneProcess {
    fn start(executable: &Path, wav: &Path) -> Self {
        Self(
            Command::new(executable)
                .args(["--ignored", "--exact", TONE_TEST, "--nocapture"])
                .env(WAV_ENV, wav)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .expect("start owned synthetic audio renderer"),
        )
    }

    fn id(&self) -> u32 {
        self.0.id()
    }

    fn finish(&mut self) {
        self.0.stdin.take();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            if let Some(status) = self.0.try_wait().expect("observe selected renderer exit") {
                assert!(status.success(), "selected renderer failed: {status}");
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("selected renderer did not exit after closing its control pipe");
    }
}

impl Drop for ToneProcess {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

// This preflight concerns the test's playback endpoint. It does not create
// or modify the production capture client.
fn default_render_check() -> windows::core::Result<bool> {
    struct ComApartment;
    impl Drop for ComApartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let _apartment = ComApartment;
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
        Ok(device.GetState()? == DEVICE_STATE_ACTIVE)
    }
}

fn write_tone(path: &Path, frequency: f64) {
    let data_size = SAMPLE_RATE * 2;
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_size).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // Mono
    wav.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    wav.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes()); // Block alignment
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_size.to_le_bytes());
    for sample in 0..SAMPLE_RATE {
        let phase = TAU * frequency * f64::from(sample) / f64::from(SAMPLE_RATE);
        wav.extend_from_slice(&((phase.sin() * 4_096.0) as i16).to_le_bytes());
    }
    fs::write(path, wav).expect("write private synthetic WAV");
}

fn tone_amplitude(samples: &[f32], frequency: f64) -> f64 {
    let angular_rate = TAU * frequency / f64::from(SAMPLE_RATE);
    let (real, imaginary) =
        samples
            .iter()
            .enumerate()
            .fold((0.0, 0.0), |(real, imaginary), (index, &value)| {
                let (sin, cos) = (angular_rate * index as f64).sin_cos();
                (
                    real + f64::from(value) * cos,
                    imaginary + f64::from(value) * sin,
                )
            });
    2.0 * real.hypot(imaginary) / samples.len() as f64
}

async fn assert_tone(ingress: &AudioIngress, expected: f64, excluded: f64) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let _ = ingress.drain();
    let mut samples = Vec::new();
    let wanted_samples = SAMPLE_RATE as usize / 2;
    loop {
        assert!(
            ingress.snapshot().failure.is_none(),
            "capture failed while measuring synthetic tone"
        );
        for frame in ingress.drain() {
            assert_eq!(frame.sample_rate, f64::from(SAMPLE_RATE));
            samples.extend_from_slice(&frame.samples);
        }
        if samples.len() >= wanted_samples {
            let window = &samples[..wanted_samples];
            let wanted = tone_amplitude(window, expected);
            let unwanted = tone_amplitude(window, excluded);
            if wanted >= 0.005 {
                assert!(
                    unwanted <= wanted * 0.05,
                    "excluded {excluded} Hz leaked into {expected} Hz capture: {unwanted:.4} versus {wanted:.4}"
                );
                println!(
                    "captured {expected} Hz positive control: amplitude {wanted:.4}, excluded {excluded} Hz: {unwanted:.4}"
                );
                return;
            }
            // Discard startup silence while waiting for the renderer to submit audio.
            samples.clear();
        }
        assert!(
            Instant::now() < deadline,
            "no audible {expected} Hz positive control from the default render endpoint"
        );
        sleep(Duration::from_millis(20)).await;
    }
}

async fn start_application(capture: &NativeCapture, path: &str) -> Arc<AudioIngress> {
    let ingress = Arc::new(AudioIngress::new(2.0));
    capture
        .start_system(
            SystemAudioSelection::Application {
                bundle_id: path.to_owned(),
            },
            Arc::clone(&ingress),
        )
        .await
        .expect("start verified application-only capture");
    ingress
}

#[tokio::test]
#[ignore = "explicit opt-in, needs a disposable interactive Windows render endpoint"]
async fn application_loopback_reopens_exact_path() {
    assert_eq!(
        std::env::var("FREELY_RUN_NATIVE_WASAPI_FIXTURE").as_deref(),
        Ok("1"),
        "explicit opt-in required for rendering the synthetic test tones"
    );
    assert!(
        default_render_check().expect("default Windows render endpoint unavailable"),
        "default Windows render endpoint is inactive"
    );
    println!("default Windows render endpoint is active");
    let fixture = tempfile::tempdir().expect("create private fixture directory");
    let controller = std::env::current_exe().expect("get test executable");
    let copy = |directory| {
        let directory = fixture.path().join(directory);
        fs::create_dir(&directory).expect("create renderer directory");
        let executable = directory.join(HELPER_NAME);
        fs::copy(&controller, &executable).expect("copy owned test helper");
        // Canonicalization can add a verbatim Windows path prefix. Use the same
        // Win32 executable path form that the production picker stores.
        executable
    };
    let selected = copy("selected");
    let other = copy("other");
    let selected_wav = fixture.path().join("selected.wav");
    let other_wav = fixture.path().join("other.wav");
    write_tone(&selected_wav, SELECTED_HZ);
    write_tone(&other_wav, OTHER_HZ);
    let mut selected_process = ToneProcess::start(&selected, &selected_wav);
    let other_process = ToneProcess::start(&other, &other_wav);
    let (_, selected_image) = process_image(selected_process.id()).expect("read selected image");
    let (_, other_image) = process_image(other_process.id()).expect("read other image");
    assert_eq!(selected_image.file_name(), other_image.file_name());
    assert_ne!(selected_image, other_image);
    let selected_path = selected_image.to_str().expect("selected image path");
    let other_path = other_image.to_str().expect("other image path");
    let selected_capture = NativeCapture::selected_application_only(Some(selected_path.into()));
    let other_capture = NativeCapture::selected_application_only(Some(other_path.into()));
    let selected_ingress = start_application(&selected_capture, selected_path).await;
    let other_ingress = start_application(&other_capture, other_path).await;
    assert_tone(&selected_ingress, SELECTED_HZ, OTHER_HZ).await;
    assert_tone(&other_ingress, OTHER_HZ, SELECTED_HZ).await;

    let previous_frames = other_ingress.snapshot().received_frames;
    selected_process.finish();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(failure) = selected_ingress.snapshot().failure {
            assert_eq!(failure, AudioCaptureError::NoApplication.to_string());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "selected process exit did not fail its capture"
        );
        sleep(Duration::from_millis(20)).await;
    }
    selected_capture.stop_system().await;
    let stopped_frames = selected_ingress.snapshot().received_frames;
    assert_tone(&other_ingress, OTHER_HZ, SELECTED_HZ).await;
    assert!(other_ingress.snapshot().received_frames > previous_frames);

    let restarted = ToneProcess::start(&selected, &selected_wav);
    assert_ne!(restarted.id(), selected_process.id());
    let (_, reopened_image) = process_image(restarted.id()).expect("read reopened image");
    assert_eq!(reopened_image, selected_image);
    let reopened_ingress = start_application(&selected_capture, selected_path).await;
    assert_tone(&reopened_ingress, SELECTED_HZ, OTHER_HZ).await;
    assert_tone(&other_ingress, OTHER_HZ, SELECTED_HZ).await;
    assert_eq!(selected_ingress.snapshot().received_frames, stopped_frames);
    let other_frames = other_ingress.snapshot().received_frames;
    selected_capture.stop_system().await;
    other_capture.stop_system().await;
    println!(
        "selected process reopened; retired capture stayed at {stopped_frames} packets; other capture advanced from {previous_frames} to {other_frames} packets"
    );
}
