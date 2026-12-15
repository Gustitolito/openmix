use openmix_compositor::{AdapterSelector, CompositorConfig, CompositorContext, SurfaceTarget};
use openmix_core::{AudioMeterFrame, MixId, ProductionSettings, StudioSnapshot};

#[test]
fn shader_modules_validate() {
    for (name, source) in openmix_compositor::shaders::ALL {
        let module = naga::front::wgsl::parse_str(source)
            .unwrap_or_else(|error| panic!("{name}: {}", error.emit_to_string(source)));
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        )
        .validate(&module)
        .unwrap_or_else(|error| panic!("{name}: {}", error.emit_to_string(source)));
    }
}

#[test]
fn software_headless_composites_empty_studio() {
    let config = CompositorConfig {
        width: 64,
        height: 64,
        adapter_selector: AdapterSelector::SoftwareFallback,
        enable_aux_mixes: [false; 3],
        ..CompositorConfig::default()
    };
    let mut compositor = CompositorContext::new_headless(config).unwrap();
    let adapter = compositor.adapter().unwrap();
    eprintln!("Headless adapter: {adapter:?}");
    if cfg!(target_os = "macos") {
        // Apple Silicon Metal exposes a unified/paravirtual GPU rather than a Cpu software adapter.
        assert_eq!(adapter.backend, wgpu::Backend::Metal);
    } else {
        assert_eq!(adapter.device_type, wgpu::DeviceType::Cpu);
    }
    assert!(compositor.outputs().is_none());
    let snapshot = StudioSnapshot::new(ProductionSettings::default());
    assert!(
        compositor
            .render_tick(1, &snapshot, &AudioMeterFrame::default())
            .unwrap()
            .submitted
    );
    let program = compositor
        .read_surface_blocking(SurfaceTarget::Program(MixId::Main))
        .unwrap();
    assert!(
        program
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| *p == [0, 0, 0, 255])
    );
    assert_eq!(compositor.take_gpu_errors(), Vec::<String>::new());
}

#[test]
fn rejects_vram_budget_before_device_bootstrap() {
    let config = CompositorConfig {
        max_vram_bytes: Some(1),
        ..CompositorConfig::default()
    };
    let error = CompositorContext::new_headless(config).unwrap_err();
    assert!(matches!(
        error,
        openmix_compositor::CompositorError::VramBudgetExceeded { required_bytes, cap_bytes: 1 } if required_bytes > 1
    ));
}
