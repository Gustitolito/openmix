//! Caption audio capture and bounded transcription, isolated from the mixer.
#![forbid(unsafe_code)]
use crate::{AudioBridgeFactory, CoreCommandSender};
use openmix_core::{
    AudioBusId, CaptionAudioSource, CaptionConfig, CaptionSourceMode, CaptionSttStatus as Status,
    CoreCommand, StudioSnapshot,
};
use std::{
    io::{Read, Seek, Write},
    path::Path,
    process::{Command, Stdio},
    sync::Arc,
    time::Duration,
};
use tokio_util::sync::CancellationToken;

fn executable(path: &Path) -> bool {
    if !path.is_absolute() || !path.is_file() || std::fs::File::open(path).is_err() {
        return false;
    }
    #[cfg(windows)]
    if !path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
    {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if !path
            .metadata()
            .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
        {
            return false;
        }
    }
    !matches!(
        path.file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str(),
        "cmd" | "powershell" | "pwsh" | "sh" | "bash" | "dash" | "zsh"
    )
}

#[must_use]
pub fn available(c: &CaptionConfig) -> bool {
    !c.enabled
        || match c.source_mode {
            CaptionSourceMode::LiveText => true,
            CaptionSourceMode::LocalHttpStt => c.endpoint().is_some(),
            CaptionSourceMode::LocalCommandStt => {
                executable(Path::new(&c.stt_command_path))
                    && (c.stt_model_path.is_empty()
                        || (Path::new(&c.stt_model_path).is_file()
                            && std::fs::File::open(&c.stt_model_path).is_ok()))
            }
        }
}

const FRAME: usize = 320;
#[derive(Default)]
struct Vad {
    filter: [f32; 7],
    phase: u8,
    frame: Vec<i16>,
    pre: std::collections::VecDeque<i16>,
    speech: Vec<i16>,
    quiet_ms: u32,
}
impl Vad {
    #[allow(clippy::cast_possible_truncation)]
    fn feed(&mut self, stereo: &[f32], c: &CaptionConfig, mut emit: impl FnMut(Vec<u8>)) {
        for pair in stereo.as_chunks::<2>().0 {
            self.filter.rotate_left(1);
            self.filter[6] = pair[0].midpoint(pair[1]);
            self.phase += 1;
            if self.phase < 3 {
                continue;
            }
            self.phase = 0;
            // Symmetric low-pass FIR, unity DC gain.
            let taps = &self.filter;
            let mono = (taps[0]
                + taps[6]
                + 6.0 * (taps[1] + taps[5])
                + 15.0 * (taps[2] + taps[4])
                + 20.0 * taps[3])
                / 64.0;
            self.frame.push((mono.clamp(-1., 1.) * 32_767.) as i16);
            if self.frame.len() != FRAME {
                continue;
            }
            let energy = self
                .frame
                .iter()
                .map(|&i| (f32::from(i) / 32_768.).powi(2))
                .sum::<f32>()
                / 320.;
            if 10. * energy.log10() >= c.vad_threshold_db {
                self.quiet_ms = 0;
                self.speech.extend(self.pre.drain(..));
            } else if self.speech.is_empty() {
                self.pre.extend(self.frame.drain(..));
                if self.pre.len() > 5 * FRAME {
                    self.pre.drain(..FRAME);
                }
                continue;
            } else {
                self.quiet_ms += 20;
            }
            self.speech.append(&mut self.frame);
            let limit = c.chunk_duration_ms.min(10_000) as usize * 16;
            if self.speech.len() >= limit || self.quiet_ms >= c.silence_flush_ms {
                let count = limit.min(self.speech.len());
                emit(wav(&self.speech[..count]));
                self.speech.drain(..count);
                self.quiet_ms = 0;
            }
        }
    }
}

fn wav(samples: &[i16]) -> Vec<u8> {
    let size = u32::try_from(samples.len() * 2).expect("bounded audio chunk");
    let mut out = b"RIFF".to_vec();
    out.extend((36 + size).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend([1, 0, 1, 0]);
    out.extend(16_000u32.to_le_bytes());
    out.extend(32_000u32.to_le_bytes());
    out.extend([2, 0, 16, 0]);
    out.extend(b"data");
    out.extend(size.to_le_bytes());
    out.extend(samples.iter().flat_map(|x| x.to_le_bytes()));
    out
}
fn http_client() -> Option<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .resolve_to_addrs(
            "localhost",
            &["127.0.0.1:0".parse().ok()?, "[::1]:0".parse().ok()?],
        )
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(10))
        .build()
        .ok()
}

async fn http(
    client: &reqwest::Client,
    c: &CaptionConfig,
    audio: &[u8],
    cancel: &CancellationToken,
) -> Option<String> {
    let url = c.endpoint()?;
    let boundary = uuid::Uuid::new_v4().simple().to_string();
    let mut body = Vec::new();
    for (name, value) in [
        ("language", c.language.as_str()),
        ("response_format", "json"),
    ] {
        write!(
            body,
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        )
        .ok()?;
    }
    write!(body,"--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"chunk.wav\"\r\nContent-Type: audio/wav\r\n\r\n").ok()?;
    body.extend(audio);
    write!(body, "\r\n--{boundary}--\r\n").ok()?;
    if cancel.is_cancelled() {
        return None;
    }
    let mut response = client
        .post(url)
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body)
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?;
    let mut result = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if result.len() + chunk.len() > 65_536 {
            return None;
        }
        result.extend(chunk);
    }
    Some(
        serde_json::from_slice::<serde_json::Value>(&result)
            .ok()?
            .get("text")?
            .as_str()?
            .to_owned(),
    )
}

async fn command(c: &CaptionConfig, audio: &[u8], cancel: &CancellationToken) -> Option<String> {
    let path = Path::new(&c.stt_command_path);
    if cancel.is_cancelled() || !executable(path) {
        return None;
    }
    let mut wav = tempfile::Builder::new().suffix(".wav").tempfile().ok()?;
    wav.write_all(audio).ok()?;
    let mut output = tempfile::tempfile().ok()?;
    let mut cmd = Command::new(path);
    if !c.stt_model_path.is_empty() {
        cmd.arg("-m").arg(&c.stt_model_path);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    if cancel.is_cancelled() {
        return None;
    }
    let mut child = cmd
        .arg("-l")
        .arg(&c.language)
        .arg("-f")
        .arg(wav.path())
        .arg("--no-timestamps")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(output.try_clone().ok()?)
        .spawn()
        .ok()?;
    wait_command(&mut child, &output, cancel).await?;
    output.rewind().ok()?;
    let mut text = String::new();
    output.take(65_536).read_to_string(&mut text).ok()?;
    Some(text)
}

async fn wait_command(
    child: &mut std::process::Child,
    output: &std::fs::File,
    cancel: &CancellationToken,
) -> Option<()> {
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(exit)) if exit.success() && !cancel.is_cancelled() => return Some(()),
            Ok(Some(_)) => return None,
            Ok(None)
                if !cancel.is_cancelled()
                    && start.elapsed() < Duration::from_secs(15)
                    && output.metadata().is_ok_and(|m| m.len() < 65_536) =>
            {
                tokio::select! {
                    () = cancel.cancelled() => {},
                    () = tokio::time::sleep(Duration::from_millis(25)) => {},
                }
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

// A layout edit must not discard speech in progress or restart the audio tap.
fn same_capture(a: &CaptionConfig, b: &CaptionConfig) -> bool {
    a.enabled == b.enabled
        && a.source_mode == b.source_mode
        && a.audio_source == b.audio_source
        && a.language == b.language
        && a.stt_endpoint_url == b.stt_endpoint_url
        && a.allow_remote_stt == b.allow_remote_stt
        && a.stt_command_path == b.stt_command_path
        && a.stt_model_path == b.stt_model_path
        && a.vad_threshold_db.to_bits() == b.vad_threshold_db.to_bits()
        && a.chunk_duration_ms == b.chunk_duration_ms
        && a.silence_flush_ms == b.silence_flush_ms
}

#[derive(Default)]
pub(crate) struct Worker {
    current: Option<(CaptionConfig, u64, CancellationToken)>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}
impl Worker {
    fn stop(&mut self) {
        if let Some((_, _, token)) = self.current.take() {
            token.cancel();
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
    pub(crate) fn sync(
        &mut self,
        s: &StudioSnapshot,
        audio: Option<&Arc<dyn AudioBridgeFactory>>,
        sender: Option<&Arc<dyn CoreCommandSender>>,
    ) {
        let c = &s.captions.config;
        let session = s.session_revision;
        if self
            .current
            .as_ref()
            .is_some_and(|(prev, id, _)| *id == session && same_capture(prev, c))
        {
            return;
        }
        self.stop();
        let (Some(audio), Some(sender)) = (audio, sender) else {
            return;
        };
        if !c.enabled || c.source_mode == CaptionSourceMode::LiveText {
            if s.captions.runtime.stt_status != Status::Idle {
                let _ = sender.try_send_core_in_session(session, status(Status::Idle));
            }
            return;
        }
        let cancel = CancellationToken::new();
        self.current = Some((c.clone(), session, cancel.clone()));
        let (c, audio, sender) = (c.clone(), audio.clone(), sender.clone());
        let feedback = sender.clone();
        let started = std::thread::Builder::new()
            .name("caption-stt".into())
            .spawn(move || {
                if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    rt.block_on(run(c, audio, sender, session, cancel));
                } else {
                    let _ = sender.try_send_core_in_session(
                        session,
                        status(Status::Error("STT unavailable".into())),
                    );
                }
            });
        if let Ok(thread) = started {
            self.thread = Some(thread);
        } else {
            let _ = feedback
                .try_send_core_in_session(session, status(Status::Error("STT unavailable".into())));
        }
    }
}
fn status(stt_status: Status) -> CoreCommand {
    CoreCommand::ReportCaptionRuntimeStatus {
        stt_status: Some(stt_status),
        cea608_packets_emitted: None,
    }
}

fn retry_delay(failures: u32) -> Duration {
    Duration::from_millis((500_u64 << failures.min(4)).min(5000))
}

async fn run(
    c: CaptionConfig,
    audio: Arc<dyn AudioBridgeFactory>,
    sender: Arc<dyn CoreCommandSender>,
    session: u64,
    cancel: CancellationToken,
) {
    let send = |cmd| {
        if !cancel.is_cancelled() {
            let _ = sender.try_send_core_in_session(session, cmd);
        }
    };
    let unavailable = || send(status(Status::Error("STT unavailable".into())));
    if !available(&c) || cancel.is_cancelled() {
        unavailable();
        return;
    }
    let tap = match c.audio_source {
        CaptionAudioSource::Master => audio.attach_bus_tap(AudioBusId::Master),
        CaptionAudioSource::Bus(bus) => audio.attach_bus_tap(bus),
        CaptionAudioSource::Input(id) => audio.attach_input_tap(id),
    };
    let Some(mut tap) = tap.filter(|t| t.sample_rate() == 48_000) else {
        unavailable();
        return;
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel(2);
    let capture = async {
        let mut vad = Vad::default();
        let mut samples = vec![0.; 1920];
        loop {
            let frames = tap.pop_stereo_interleaved(&mut samples);
            vad.feed(&samples[..frames * 2], &c, |chunk| {
                let _ = tx.try_send(chunk);
            });
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let transcribe = async {
        let client = if c.source_mode == CaptionSourceMode::LocalHttpStt {
            let Some(client) = http_client() else {
                unavailable();
                return;
            };
            Some(client)
        } else {
            None
        };
        let mut failures = 0;
        send(status(Status::Listening));
        loop {
            let chunk = tokio::select! {()=cancel.cancelled()=>return,Some(chunk)=rx.recv()=>chunk};
            send(status(Status::Transcribing));
            let result = if let Some(client) = &client {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => return,
                    result = http(client, &c, &chunk, &cancel) => result,
                }
            } else {
                command(&c, &chunk, &cancel).await
            };
            if let Some(text) = result {
                failures = 0;
                if !text.trim().is_empty() {
                    send(CoreCommand::PushCaptionText {
                        text: text.trim().into(),
                        is_final: true,
                        speaker: None,
                    });
                }
                send(status(Status::Listening));
            } else {
                unavailable();
                tokio::select! {
                    () = cancel.cancelled() => return,
                    () = tokio::time::sleep(retry_delay(failures)) => {},
                }
                failures = failures.saturating_add(1);
            }
        }
    };
    tokio::select! {()=capture=>{},()=transcribe=>{}}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AudioBusTap, AudioIngestStream, VideoError};
    use openmix_core::InputId;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    #[derive(Debug)]
    struct Speech(u64);
    impl AudioBusTap for Speech {
        fn pop_stereo_interleaved(&mut self, samples: &mut [f32]) -> usize {
            samples.fill(if self.0 < 9600 { 0.25 } else { 0.0 });
            self.0 += 960;
            samples.len() / 2
        }
        fn available_frames(&self) -> usize {
            960
        }
        fn bus(&self) -> AudioBusId {
            AudioBusId::Master
        }
        fn sample_rate(&self) -> u32 {
            48_000
        }
        fn samples_read(&self) -> u64 {
            self.0
        }
        fn dropped_frames(&self) -> u64 {
            0
        }
    }
    impl AudioBridgeFactory for Speech {
        fn attach_bus_tap(&self, bus: AudioBusId) -> Option<Box<dyn AudioBusTap>> {
            assert_eq!(bus, AudioBusId::Master);
            Some(Box::new(Self(0)))
        }
        fn attach_input_ingest(
            &self,
            _: InputId,
            _: u32,
            _: u8,
        ) -> Option<Box<dyn AudioIngestStream>> {
            None
        }
    }
    #[derive(Debug)]
    struct Feedback(tokio::sync::mpsc::UnboundedSender<CoreCommand>);
    impl CoreCommandSender for Feedback {
        fn try_send_core(&self, cmd: CoreCommand) -> Result<(), VideoError> {
            self.0.send(cmd).unwrap();
            Ok(())
        }
    }
    #[test]
    fn resync_cancels_and_joins_command_before_returning() {
        if std::env::var_os("OPENMIX_STT_WAIT_CHILD").is_some() {
            std::thread::sleep(Duration::from_secs(10));
            return;
        }
        let wav = tempfile::NamedTempFile::new().unwrap();
        let path = wav.path().to_owned();
        let cancel = CancellationToken::new();
        let mut worker = Worker {
            current: Some((
                CaptionConfig {
                    enabled: true,
                    ..Default::default()
                },
                1,
                cancel.clone(),
            )),
            thread: None,
        };
        let (ready, started) = std::sync::mpsc::channel();
        let (done, reaped) = std::sync::mpsc::channel();
        worker.thread = Some(std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap();
            let mut child = Command::new(std::env::current_exe().unwrap())
                .arg("resync_cancels_and_joins_command_before_returning")
                .env("OPENMIX_STT_WAIT_CHILD", "1")
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            ready.send(()).unwrap();
            let result = runtime.block_on(wait_command(&mut child, wav.as_file(), &cancel));
            done.send(result.is_none() && child.try_wait().unwrap().is_some())
                .unwrap();
        }));
        started.recv_timeout(Duration::from_secs(20)).unwrap();
        let snapshot =
            openmix_core::StudioEngine::new(openmix_core::ProductionSettings::default()).snapshot();
        worker.sync(&snapshot, None, None);
        assert!(reaped.try_recv().unwrap());
        assert!(!path.exists());
    }

    #[test]
    fn retries_are_bounded() {
        assert_eq!(
            [0, 1, 2, 3, 4, u32::MAX].map(|count| retry_delay(count).as_millis()),
            [500, 1000, 2000, 4000, 5000, 5000]
        );
    }

    #[tokio::test]
    async fn dropping_worker_interrupts_stalled_localhost_request_and_joins() {
        let Ok(listener) = tokio::net::TcpListener::bind("[::1]:0").await else {
            return;
        };
        let mut snapshot =
            openmix_core::StudioEngine::new(openmix_core::ProductionSettings::default()).snapshot();
        snapshot.captions.config = CaptionConfig {
            enabled: true,
            source_mode: CaptionSourceMode::LocalHttpStt,
            stt_endpoint_url: format!(
                "http://localhost:{}/inference",
                listener.local_addr().unwrap().port()
            ),
            silence_flush_ms: 200,
            ..Default::default()
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut worker = Worker::default();
        worker.sync(
            &snapshot,
            Some(&(Arc::new(Speech(0)) as Arc<dyn AudioBridgeFactory>)),
            Some(&(Arc::new(Feedback(tx)) as Arc<dyn CoreCommandSender>)),
        );
        let (_socket, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
            .await
            .unwrap()
            .unwrap();
        let start = std::time::Instant::now();
        drop(worker);
        assert!(rx.is_closed());
        assert!(start.elapsed() < Duration::from_secs(2));
        while let Ok(cmd) = rx.try_recv() {
            assert!(!matches!(cmd, CoreCommand::PushCaptionText { .. }));
        }
    }

    #[tokio::test]
    async fn speech_to_loopback_multipart_to_final_cue() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = CaptionConfig {
            enabled: true,
            source_mode: CaptionSourceMode::LocalHttpStt,
            stt_endpoint_url: format!("http://{}/inference", listener.local_addr().unwrap()),
            silence_flush_ms: 200,
            ..Default::default()
        };
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            loop {
                assert!(socket.read_buf(&mut bytes).await.unwrap() > 0);
                if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&bytes[..end]).to_ascii_lowercase();
                    let len = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length: "))
                        .unwrap()
                        .parse::<usize>()
                        .unwrap();
                    if bytes.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            let body = String::from_utf8_lossy(&bytes);
            assert!(
                body.contains("multipart/form-data; boundary=")
                    && body.contains("filename=\"chunk.wav\"")
                    && body.contains("name=\"language\"\r\n\r\nen")
                    && body.contains("name=\"response_format\"\r\n\r\njson")
            );
            let offset = bytes.windows(4).position(|w| w == b"RIFF").unwrap();
            assert_eq!(&bytes[offset + 24..offset + 28], &16_000u32.to_le_bytes());
            assert_eq!(&bytes[offset + 22..offset + 24], &1u16.to_le_bytes());
            let result = r#"{"text":"Olá mundo"}"#;
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{result}",
                        result.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        });
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let token = CancellationToken::new();
        let task = run(
            config,
            Arc::new(Speech(0)),
            Arc::new(Feedback(tx)),
            1,
            token.clone(),
        );
        let verify = async {
            server.await.unwrap();
            while let Some(cmd) = rx.recv().await {
                if let CoreCommand::PushCaptionText {
                    text,
                    is_final,
                    speaker: None,
                } = cmd
                {
                    assert_eq!(text, "Olá mundo");
                    assert!(is_final);
                    token.cancel();
                    return;
                }
            }
            panic!("no cue")
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(task, verify);
        })
        .await
        .unwrap();
    }
    #[test]
    fn silence_preroll_and_duration_limit() {
        let config = CaptionConfig {
            chunk_duration_ms: 500,
            ..Default::default()
        };
        let mut vad = Vad::default();
        vad.feed(&vec![0.; 48_000], &config, |_| panic!("silence"));
        let mut chunks = Vec::new();
        vad.feed(&vec![0.4; 38_400], &config, |wav| chunks.push(wav));
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].len(), 44 + 16_000);
        assert!(chunks[0][44..3244].iter().all(|b| *b == 0));
    }
}
