#![forbid(unsafe_code)]
use openmix_core::{FrameRate, OutputRoutingSource, ProductionSettings, StudioEngine};
use openmix_video::{
    ClockMode, Colorimetry, CompositorOutputFrame, CompositorOutputTap, NativeVirtualCameraBackend,
    OutputSinkConfig, PixelFormat, VideoEngine,
};
use std::sync::Arc;
#[derive(Debug)]
struct Preview;
impl CompositorOutputTap for Preview {
    fn try_recv_output(&self, source: OutputRoutingSource) -> Option<CompositorOutputFrame> {
        (source == OutputRoutingSource::Preview).then(|| CompositorOutputFrame::TightReadback {
            tick_id: 1,
            pts_ns: 0,
            frame_rate: FrameRate::new(30, 1),
            width: 4,
            height: 2,
            format: PixelFormat::Rgba8,
            colorimetry: Colorimetry::SRGB_FULL,
            data: [240, 12, 10, 255].repeat(8).into(),
        })
    }
}
#[derive(Debug, Default)]
struct Reports(std::sync::atomic::AtomicU64);
impl openmix_video::CoreCommandSender for Reports {
    fn try_send_core(
        &self,
        cmd: openmix_core::CoreCommand,
    ) -> Result<(), openmix_video::VideoError> {
        if let openmix_core::CoreCommand::ReportExternalOutputStatus {
            backend,
            frames_sent,
            last_error,
        } = cmd
        {
            let expected_backend = if cfg!(target_os = "macos") {
                "macos-mjpeg-bridge"
            } else {
                "OpenMix Virtual Camera"
            };
            assert_eq!(backend, expected_backend);
            assert_eq!(last_error, None);
            self.0
                .store(frames_sent, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(())
    }
}
#[test]
fn routes_preview_and_encodes_on_demand() {
    let mut snapshot = StudioEngine::new(ProductionSettings::default()).snapshot();
    snapshot.outputs.external.source = OutputRoutingSource::Preview;
    snapshot.outputs.external.active = true;
    snapshot.outputs.external.virtual_camera_name = "Test Camera".into();
    let backend = Arc::new(NativeVirtualCameraBackend::named(
        uuid::Uuid::new_v4().to_string(),
    ));
    let reports = Arc::new(Reports::default());
    let engine = VideoEngine::builder()
        .with_core_sender(reports.clone())
        .with_clock_mode(ClockMode::ManualStep)
        .with_external_output_backend(backend.clone())
        .with_compositor_output_tap(Arc::new(Preview))
        .build(Arc::new(snapshot), OutputSinkConfig::default())
        .unwrap();
    engine.step().unwrap();
    let status = backend.snapshot();
    assert_eq!(status.name, "Test Camera");
    assert_eq!(status.frames_sent, 1);
    assert_eq!(reports.0.load(std::sync::atomic::Ordering::Relaxed), 1);
    let (seq, jpeg) = backend.latest_jpeg_frame().unwrap();
    assert_eq!(seq, 1);
    let decoded = image::load_from_memory(&jpeg).unwrap().to_rgb8();
    assert_eq!(decoded.dimensions(), (4, 2));
    assert!(decoded.get_pixel(0, 0)[0] > 225);
    drop(engine);
    assert!(!backend.snapshot().active);
}
