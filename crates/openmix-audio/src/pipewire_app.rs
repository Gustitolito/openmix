#![forbid(unsafe_code)]
use crate::AudioApplicationInfo;
fn nodes(json: &str) -> Vec<(AudioApplicationInfo, u64)> {
    let Ok(items) = serde_json::from_str::<Vec<serde_json::Value>>(json) else {
        return vec![];
    };
    items
        .iter()
        .filter_map(|item| {
            let p = &item["info"]["props"];
            if p["media.class"] != "Stream/Output/Audio" {
                return None;
            }
            let number = |key: &str| p[key].as_u64().or_else(|| p[key].as_str()?.parse().ok());
            let pid = u32::try_from(number("application.process.id")?).ok()?;
            let name = p["application.name"]
                .as_str()
                .or_else(|| p["node.name"].as_str())?;
            Some((
                AudioApplicationInfo {
                    pid,
                    process_name: name.into(),
                    window_title: p["media.name"].as_str().map(String::from),
                    has_active_audio_session: true,
                    backend: "pipewire".into(),
                },
                number("object.serial")?,
            ))
        })
        .collect()
}
#[must_use]
pub fn parse_pw_dump_apps(json: &str) -> Vec<AudioApplicationInfo> {
    let mut apps: Vec<_> = nodes(json).into_iter().map(|v| v.0).collect();
    apps.sort_by_key(|a| a.pid);
    apps.dedup_by_key(|a| a.pid);
    apps
}
#[cfg(target_os = "linux")]
pub(crate) use native::*;
#[cfg(target_os = "linux")]
mod native {
    use super::{AudioApplicationInfo, nodes, parse_pw_dump_apps};
    use std::{
        io::Read,
        process::{Command, Stdio},
        sync::atomic::{AtomicBool, Ordering},
        thread,
        time::Duration,
    };
    // Drain stdout concurrently so a large graph cannot fill the pipe while
    // the supervisor waits. A stalled daemon must not trap the capture worker.
    fn dump() -> String {
        let Ok(mut child) = Command::new("pw-dump")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            return String::new();
        };
        let mut pipe = child.stdout.take().unwrap();
        thread::scope(|scope| {
            let reader = scope.spawn(move || {
                let mut json = String::new();
                let _ = pipe.read_to_string(&mut json);
                json
            });
            for _ in 0..50 {
                if reader.is_finished() {
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
            let _ = child.kill();
            let _ = child.wait();
            reader.join().unwrap_or_default()
        })
    }
    pub(crate) fn enumerate() -> Vec<AudioApplicationInfo> {
        parse_pw_dump_apps(&dump())
    }
    pub(crate) fn capture(
        producer: &mut crate::AudioInputProducer,
        spec: &crate::AppAudioCaptureSpec,
        stop: &AtomicBool,
    ) {
        if spec.exclude_target {
            return;
        }
        let Some((_, serial)) = nodes(&dump())
            .into_iter()
            .filter_map(|(a, s)| Some((crate::app_audio::score(spec, &a)?, s)))
            .max()
        else {
            return;
        };
        let Ok(mut child) = Command::new("pw-record")
            .args([
                "--target",
                &serial.to_string(),
                "--format",
                "f32",
                "--rate",
                &producer.sample_rate().to_string(),
                "--channels",
                "2",
                "-",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            return;
        };
        let mut pipe = child.stdout.take().unwrap();
        let activity = std::sync::atomic::AtomicU64::new(0);
        thread::scope(|scope| {
            let progress = &activity;
            let reader = scope.spawn(move || {
                let mut bytes = [0; 2048];
                let mut pcm = [0.0; 512];
                while pipe.read_exact(&mut bytes).is_ok() {
                    for (v, b) in pcm.iter_mut().zip(bytes.as_chunks::<4>().0) {
                        *v = f32::from_le_bytes(*b);
                    }
                    producer.push_interleaved(&pcm);
                    progress.fetch_add(1, Ordering::Relaxed);
                }
            });
            let mut idle = 0;
            while !stop.load(Ordering::Acquire) && !reader.is_finished() {
                if activity.swap(0, Ordering::Relaxed) == 0 {
                    idle += 1;
                } else {
                    idle = 0;
                }
                if idle >= 15 {
                    break;
                }
                thread::park_timeout(Duration::from_millis(20));
            }
            let _ = child.kill();
            let _ = child.wait();
        });
    }
}
#[test]
fn parse() {
    let json = r#"[{"info":{"props":{"media.class":"Stream/Output/Audio","application.name":"Music","application.process.id":"42","object.serial":73}}},{"info":{"props":{"media.class":"Stream/Output/Audio","node.name":"Player","application.process.id":51,"object.serial":"99"}}},{"info":{"props":{"media.class":"Stream/Input/Audio"}}}]"#;
    let a = parse_pw_dump_apps(json);
    assert_eq!(a.len(), 2);
    assert_eq!(a[0].pid, 42);
    assert_eq!(a[1].process_name, "Player");
    assert_eq!(nodes(json)[1].1, 99);
    assert_eq!(parse_pw_dump_apps("invalid"), vec![]);
}
