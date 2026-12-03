#[cfg(target_os = "macos")]
fn main() -> anyhow::Result<()> {
    macos::run()
}

#[cfg(not(target_os = "macos"))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("This Core Audio process-tap probe runs on macOS.");
}

#[cfg(target_os = "macos")]
#[path = "spike_c_audio_tap/qa_evidence.rs"]
mod qa_evidence;

#[cfg(target_os = "macos")]
mod macos {
    use anyhow::{bail, Context, Result};
    use freely_audio::AudioIngress;
    use freely_platform_mac::audio_capture::{
        list_audio_applications, list_microphones, CoreAudioInputStream,
    };
    use freely_platform_mac::audio_tap::{
        list_audio_processes, resolve_target_process_objects, AudioTapError, CaptureScope,
        CoreAudioProcessTap,
    };
    use std::collections::{BTreeMap, BTreeSet};
    use std::fs::OpenOptions;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    pub fn run() -> Result<()> {
        let mut args = std::env::args().skip(1);
        let mut selection = None;
        let mut capture_seconds = None;
        let mut output = None;
        let mut qa_evidence_dir = None;
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--probe-tap" if selection.is_none() => {
                    let pid = args
                        .next()
                        .context("Specify a PID after --probe-tap")?
                        .parse::<i32>()?;
                    let bundle_id = args.next().context("Specify a bundle ID after the PID")?;
                    selection = Some(CaptureScope::Application { pid, bundle_id });
                }
                "--capture-seconds" if capture_seconds.is_none() => {
                    let seconds = args
                        .next()
                        .context("Specify a duration after --capture-seconds")?
                        .parse::<u64>()?;
                    if !(1..=60).contains(&seconds) {
                        bail!("Specify a capture duration from 1 to 60 seconds.");
                    }
                    capture_seconds = Some(seconds);
                }
                "--output" if output.is_none() => {
                    output = Some(PathBuf::from(
                        args.next().context("Specify an output path")?,
                    ));
                }
                "--qa-evidence-dir" if qa_evidence_dir.is_none() => {
                    qa_evidence_dir = Some(PathBuf::from(
                        args.next()
                            .context("Specify a new private capture directory")?,
                    ));
                }
                "--help" => {
                    println!(
                        "spike_c_audio_tap [--probe-tap PID BUNDLE_ID [--capture-seconds N]] [--output NEW_FILE]"
                    );
                    println!("spike_c_audio_tap --probe-tap PID local.freely.capture-fixture --capture-seconds N --qa-evidence-dir NEW_PRIVATE_DIRECTORY");
                    return Ok(());
                }
                other => bail!("Unexpected argument: {other}"),
            }
        }
        if capture_seconds.is_some() && selection.is_none() {
            bail!("Choose a PID and bundle ID with --probe-tap before testing audio delivery.");
        }
        if let Some(directory) = qa_evidence_dir {
            let (Some(CaptureScope::Application { pid, bundle_id }), Some(seconds), None) =
                (selection, capture_seconds, output)
            else {
                bail!(
                    "QA evidence requires a fixture PID, bundle ID and duration, without --output."
                );
            };
            return super::qa_evidence::record(pid, bundle_id, seconds, &directory);
        }

        let own_pid = std::process::id() as i32;
        let processes = list_audio_processes()?;
        let unique_bundles: BTreeSet<_> = processes
            .iter()
            .map(|process| process.bundle_id.as_str())
            .filter(|id| !id.is_empty())
            .collect();
        let applications = list_audio_applications();
        let mut known_matches = BTreeMap::new();
        for bundle_id in [
            "com.google.Chrome",
            "us.zoom.xos",
            "com.microsoft.teams2",
            "com.apple.Safari",
            "org.mozilla.firefox",
        ] {
            let mut instances = applications.iter().filter(|app| app.bundle_id == bundle_id);
            if let (Some(app), None) = (instances.next(), instances.next()) {
                if let Ok(objects) =
                    resolve_target_process_objects(&processes, app.pid, bundle_id, own_pid)
                {
                    known_matches.insert(bundle_id, objects.len());
                }
            }
        }
        let absent = CaptureScope::Application {
            pid: i32::MAX,
            bundle_id: "local.freely.missing-fixture".into(),
        };
        let missing_target_rejected = matches!(
            CoreAudioProcessTap::create(absent),
            Err(AudioTapError::TargetNotRunning)
        );

        let tap_probe = match (selection, capture_seconds) {
            (Some(scope), Some(seconds)) => capture_probe(scope, seconds),
            (Some(scope), None) => match CoreAudioProcessTap::create(scope) {
                Ok(tap) => {
                    let included_object_count = tap.included_objects().len();
                    drop(tap);
                    serde_json::json!({
                        "status": "created",
                        "included_object_count": included_object_count,
                    })
                }
                Err(error) => serde_json::json!({
                    "status": "failed",
                    "error": error.to_string(),
                }),
            },
            (None, _) => serde_json::json!({ "status": "skipped_without_selected_application" }),
        };
        let tap_failed = tap_probe["status"] == "failed";
        let report = serde_json::json!({
            "phase": "phase0-spike-c-audio-tap",
            "coreaudio_process_object_count": processes.len(),
            "unique_bundle_count": unique_bundles.len(),
            "microphone_device_count": list_microphones().len(),
            "application_count": applications.len(),
            "known_meeting_or_browser_matches": known_matches,
            "missing_target_rejected_before_tap": missing_target_rejected,
            "tap_probe": tap_probe,
            "audio_permission_purpose_key": "NSAudioCaptureUsageDescription",
            "audio_delivery_verified": tap_probe["status"] == "delivered_audio",
            "permission_prompt_verified": false,
        });
        let json = serde_json::to_string_pretty(&report)?;
        println!("{json}");
        if let Some(path) = output {
            use std::io::Write;
            let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
            writeln!(file, "{json}")?;
        }
        if !missing_target_rejected || tap_failed {
            bail!("The Core Audio process tap check failed.");
        }
        Ok(())
    }

    fn capture_probe(scope: CaptureScope, seconds: u64) -> serde_json::Value {
        let ingress = Arc::new(AudioIngress::default());
        let stream = match CoreAudioInputStream::start_process_tap(scope, Arc::clone(&ingress)) {
            Ok(stream) => stream,
            Err(error) => {
                return serde_json::json!({ "status": "failed", "error": error.to_string() });
            }
        };
        let deadline = Instant::now() + Duration::from_secs(seconds);
        let mut peak = 0.0f32;
        while Instant::now() < deadline {
            // Drain PCM locally and retain only numeric acceptance evidence.
            let _ = ingress.drain_batch();
            let snapshot = ingress.snapshot();
            peak = peak.max(snapshot.peak);
            if snapshot.failure.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        stream.stop();
        let final_state = ingress.snapshot();
        let clean = final_state.received_frames > 0
            && peak > 0.000_01
            && final_state.dropped_seconds == 0.0
            && final_state.failure.is_none()
            && !ingress.is_accepting();
        serde_json::json!({
            "status": if clean { "delivered_audio" } else { "failed" },
            "received_frames": final_state.received_frames,
            "non_silent_audio": peak > 0.000_01,
            "dropped_seconds": final_state.dropped_seconds,
            "ingress_closed": !ingress.is_accepting(),
            "source_failure": final_state.failure,
        })
    }
}
