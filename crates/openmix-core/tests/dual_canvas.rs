mod common;
use openmix_core::{
    CoreCommand as C, CoreError, DualCanvasConfig, OutputRoutingSource as Route, VerticalFraming,
    VerticalSafeAreaPreset,
};

#[test]
fn independent_program_tally_history_and_live_protection() {
    let mut engine = common::engine();
    common::add_video(&mut engine, 1, "Wide");
    let input = common::add_video(&mut engine, 2, "Portrait");
    let mut config = DualCanvasConfig {
        enabled: true,
        follow_main_program: false,
        program_input: Some(input),
        ..Default::default()
    };
    config
        .input_framings
        .insert(input.to_string(), VerticalFraming::default());
    engine
        .apply(C::SetFullscreenSource {
            output_index: 2,
            source: Route::VerticalProgram,
        })
        .unwrap();
    engine
        .apply(C::SetDualCanvasConfig {
            config: config.clone(),
        })
        .unwrap();
    assert!(engine.state().is_visible_on_any_output(input));
    assert!(engine.state().tally_program_set().contains(&input));
    assert!(
        engine
            .state()
            .input_feeds_route(input, Route::VerticalProgram)
    );
    engine
        .apply(C::SetFullscreen {
            output_index: 2,
            active: true,
        })
        .unwrap();
    config.width = 720;
    for command in [
        C::SetDualCanvasConfig { config },
        C::SetDualCanvasEnabled { enabled: false },
        C::RemoveInput { id: input },
        C::Undo,
    ] {
        assert!(matches!(engine.apply(command), Err(CoreError::Conflict(_))));
    }
    engine
        .apply(C::SetDualCanvasSafeArea {
            safe_area: VerticalSafeAreaPreset::Reels,
        })
        .unwrap();
    engine.apply(C::Undo).unwrap();
    engine
        .apply(C::SetFullscreen {
            output_index: 2,
            active: false,
        })
        .unwrap();
    engine.apply(C::RemoveInput { id: input }).unwrap();
    let v = &engine.state().outputs.dual_canvas;
    assert!(v.input_framings.is_empty() && v.program_input.is_none());
    engine.apply(C::Undo).unwrap();
    assert_eq!(
        engine.state().outputs.dual_canvas.program_input,
        Some(input)
    );
    engine
        .apply(C::SetDualCanvasEnabled { enabled: false })
        .unwrap();
    engine
        .apply(C::SetDualCanvasProgram { input: None })
        .unwrap();
    engine.apply(C::Undo).unwrap();
    assert!(engine.state().outputs.dual_canvas.enabled);
    assert!(engine.state().outputs.dual_canvas.program_input.is_none());
}

#[test]
fn rejects_noncanonical_stale_and_invalid_framing() {
    let mut engine = common::engine();
    let input = common::add_video(&mut engine, 0xab, "A");
    for key in [
        input.to_string().to_uppercase(),
        common::id(3).to_string(),
        "bad".into(),
    ] {
        let mut config = DualCanvasConfig::default();
        config
            .input_framings
            .insert(key, VerticalFraming::default());
        assert!(engine.apply(C::SetDualCanvasConfig { config }).is_err());
    }
    let mut f = VerticalFraming::default();
    f.crop.left = 0.75;
    f.crop.right = 0.25;
    assert!(f.validate().is_err());
    f.crop.left = 0.;
    f.transform.rotation_y_deg = f32::NAN;
    assert!(
        engine
            .apply(C::SetDualCanvasInputFraming { input, framing: f })
            .is_err()
    );
    for (width, height) in [(63, 64), (64, 65), (4322, 7680), (4320, 7682)] {
        assert!(
            engine
                .apply(C::SetDualCanvasConfig {
                    config: DualCanvasConfig {
                        width,
                        height,
                        ..Default::default()
                    }
                })
                .is_err()
        );
    }
}
