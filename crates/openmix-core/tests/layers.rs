//! `MultiView` layer stacks, per-input visual pipeline validation, and cycle detection.

mod common;

use common::{
    add, add_cmd, add_color, apply, assert_noop, assert_rejected, engine, has_event, id, reject,
};
use openmix_core::{
    AspectFitMode, BorderConfig, ChromaKeyConfig, ColorCorrectionConfig, CoreCommand, CoreError,
    CropRect, InputId, InputSourceConfig, LayerConfig, LayerSlot, LumaKeyConfig, StudioEngine,
    StudioEventKind, Transform2D3D,
};

fn set_layer(parent: InputId, layer_slot: LayerSlot, layer: Option<LayerConfig>) -> CoreCommand {
    CoreCommand::SetLayer {
        parent,
        layer_slot,
        layer,
    }
}

fn hidden(source: InputId) -> LayerConfig {
    LayerConfig {
        visible: false,
        ..LayerConfig::new(source)
    }
}

fn layer_of(engine: &StudioEngine, parent: InputId, slot: LayerSlot) -> Option<LayerConfig> {
    engine
        .state()
        .input_by_id(parent)
        .and_then(|record| record.layers.get(slot).cloned())
}

#[test]
fn layer_slot_index_number_and_key_mappings() {
    assert_eq!(LayerSlot::ALL.len(), 10);
    for (index, slot) in LayerSlot::ALL.into_iter().enumerate() {
        let number = u8::try_from(index + 1).expect("small");
        let key = format!("L{number}");
        assert_eq!(slot.index(), index);
        assert_eq!(slot.number(), number);
        assert_eq!(slot.key(), key);
        assert_eq!(slot.to_string(), key);
        assert_eq!(LayerSlot::from_key(&key), Some(slot));
        assert_eq!(LayerSlot::from_number(number), Some(slot));
        assert_eq!(LayerSlot::from_index(index), Some(slot));
        assert_eq!(LayerSlot::try_from(number), Ok(slot));
    }
    assert_eq!(LayerSlot::L1 as u8, 1);
    assert_eq!(LayerSlot::L10 as u8, 10);
    for bad in ["L0", "L11", "l1", "1", ""] {
        assert_eq!(LayerSlot::from_key(bad), None, "{bad}");
    }
    assert_eq!(LayerSlot::from_number(0), None);
    assert_eq!(LayerSlot::from_number(11), None);
    assert_eq!(LayerSlot::from_index(10), None);
    assert!(LayerSlot::try_from(11).is_err());
}

#[test]
fn all_ten_layer_slots_populate_and_clear() {
    let mut engine = engine();
    let parent = add_color(&mut engine, 1, "Parent");
    let sources: Vec<InputId> = (0..10u8)
        .map(|n| add_color(&mut engine, 100 + u128::from(n), &format!("S{n}")))
        .collect();
    for (slot, source) in LayerSlot::ALL.into_iter().zip(&sources) {
        let outcome = apply(
            &mut engine,
            set_layer(parent, slot, Some(LayerConfig::new(*source))),
        );
        assert!(has_event(
            &outcome,
            &StudioEventKind::InputUpdated { id: parent }
        ));
    }
    let record = engine.state().input_by_id(parent).expect("parent");
    let stacked: Vec<(LayerSlot, InputId)> = record
        .layers
        .iter()
        .map(|(slot, layer)| (slot, layer.source))
        .collect();
    let expected: Vec<(LayerSlot, InputId)> = LayerSlot::ALL.into_iter().zip(sources).collect();
    assert_eq!(stacked, expected, "L1 bottom .. L10 top");
    assert!(engine.state().preset_dirty);

    for slot in LayerSlot::ALL {
        apply(&mut engine, set_layer(parent, slot, None));
        assert!(layer_of(&engine, parent, slot).is_none());
    }
    assert!(
        engine
            .state()
            .input_by_id(parent)
            .expect("parent")
            .layers
            .is_empty()
    );
    assert_noop(&mut engine, set_layer(parent, LayerSlot::L4, None));
}

#[test]
fn layer_edits_update_populated_slots_only() {
    let mut engine = engine();
    let parent = add_color(&mut engine, 1, "Parent");
    let source = add_color(&mut engine, 2, "Source");
    apply(
        &mut engine,
        set_layer(parent, LayerSlot::L3, Some(LayerConfig::new(source))),
    );

    apply(
        &mut engine,
        CoreCommand::SetLayerVisibility {
            parent,
            layer_slot: LayerSlot::L3,
            visible: false,
        },
    );
    assert!(
        !layer_of(&engine, parent, LayerSlot::L3)
            .expect("layer")
            .visible
    );
    assert_noop(
        &mut engine,
        CoreCommand::SetLayerVisibility {
            parent,
            layer_slot: LayerSlot::L3,
            visible: false,
        },
    );

    let transform = Transform2D3D {
        pan_x: -0.5,
        pan_y: 0.25,
        zoom_x: 0.5,
        zoom_y: 0.5,
        ..Transform2D3D::default()
    };
    apply(
        &mut engine,
        CoreCommand::SetLayerTransform {
            parent,
            layer_slot: LayerSlot::L3,
            transform,
        },
    );
    let crop = CropRect {
        left: 0.1,
        top: 0.2,
        right: 0.3,
        bottom: 0.4,
    };
    apply(
        &mut engine,
        CoreCommand::SetLayerCrop {
            parent,
            layer_slot: LayerSlot::L3,
            crop,
        },
    );
    let layer = layer_of(&engine, parent, LayerSlot::L3).expect("layer");
    assert_eq!((layer.transform, layer.crop), (transform, crop));

    let empty = |field: &'static str| CoreError::InvalidParameter {
        field,
        detail: format!("L7 is empty on input {parent}"),
    };
    assert_rejected(
        &mut engine,
        CoreCommand::SetLayerVisibility {
            parent,
            layer_slot: LayerSlot::L7,
            visible: true,
        },
        &empty("layer_slot"),
    );
    assert_rejected(
        &mut engine,
        CoreCommand::SetLayerTransform {
            parent,
            layer_slot: LayerSlot::L7,
            transform,
        },
        &empty("layer_slot"),
    );
    assert_rejected(
        &mut engine,
        CoreCommand::SetLayerCrop {
            parent,
            layer_slot: LayerSlot::L7,
            crop,
        },
        &empty("layer_slot"),
    );
    assert_rejected(
        &mut engine,
        set_layer(id(99), LayerSlot::L1, Some(LayerConfig::new(source))),
        &CoreError::InputNotFound(id(99)),
    );
    assert_rejected(
        &mut engine,
        set_layer(parent, LayerSlot::L1, Some(LayerConfig::new(id(98)))),
        &CoreError::InputNotFound(id(98)),
    );
}

#[test]
fn input_transform_sets_and_resets() {
    let mut engine = engine();
    let input = add_color(&mut engine, 1, "Input");
    let record = |engine: &StudioEngine| engine.state().input_by_id(input).expect("input").clone();

    let transform = Transform2D3D {
        rotation_z_deg: 45.0,
        zoom_x: 2.0,
        ..Transform2D3D::default()
    };
    apply(
        &mut engine,
        CoreCommand::SetInputTransform {
            id: input,
            transform,
        },
    );
    assert_eq!(record(&engine).transform, transform);
    apply(&mut engine, CoreCommand::ResetInputTransform { id: input });
    assert_eq!(record(&engine).transform, Transform2D3D::default());
}

#[test]
fn input_crop_fit_keys_and_grading_apply_and_reset() {
    let mut engine = engine();
    let input = add_color(&mut engine, 1, "Input");
    let record = |engine: &StudioEngine| engine.state().input_by_id(input).expect("input").clone();
    let crop = CropRect {
        left: 0.25,
        right: 0.25,
        top: 0.0,
        bottom: 0.5,
    };
    apply(&mut engine, CoreCommand::SetInputCrop { id: input, crop });
    apply(
        &mut engine,
        CoreCommand::SetInputFitMode {
            id: input,
            fit_mode: AspectFitMode::PixelExact,
        },
    );
    let chroma = ChromaKeyConfig {
        enabled: true,
        key_color_rgb: [0, 0, 255],
        similarity: 0.4,
        ..ChromaKeyConfig::default()
    };
    apply(
        &mut engine,
        CoreCommand::SetInputChromaKey {
            id: input,
            config: chroma,
        },
    );
    let luma = LumaKeyConfig {
        enabled: true,
        threshold_min: 0.1,
        threshold_max: 0.9,
        smoothness: 0.2,
        invert: true,
    };
    apply(
        &mut engine,
        CoreCommand::SetInputLumaKey {
            id: input,
            config: luma,
        },
    );
    let grade = ColorCorrectionConfig {
        enabled: true,
        lift: [0.1, 0.0, -0.1],
        gamma: [1.2; 3],
        hue_deg: -90.0,
        ..ColorCorrectionConfig::default()
    };
    apply(
        &mut engine,
        CoreCommand::SetInputColorCorrection {
            id: input,
            config: grade,
        },
    );
    let current = record(&engine);
    assert_eq!(current.crop, crop);
    assert_eq!(current.fit_mode, AspectFitMode::PixelExact);
    assert_eq!(
        (
            current.chroma_key,
            current.luma_key,
            current.color_correction
        ),
        (chroma, luma, grade)
    );
    apply(
        &mut engine,
        CoreCommand::ResetInputColorCorrection { id: input },
    );
    assert_eq!(
        record(&engine).color_correction,
        ColorCorrectionConfig::default()
    );

    let inverted = LumaKeyConfig {
        threshold_min: 0.8,
        threshold_max: 0.2,
        ..LumaKeyConfig::default()
    };
    let err = reject(
        &mut engine,
        CoreCommand::SetInputLumaKey {
            id: input,
            config: inverted,
        },
    );
    assert!(matches!(
        err,
        CoreError::InvalidParameter {
            field: "luma_key.threshold_min",
            ..
        }
    ));
}

#[test]
fn dynamic_title_fields_are_set_and_validated() {
    let mut engine = engine();
    let input = add_color(&mut engine, 1, "Input");
    let record = |engine: &StudioEngine| engine.state().input_by_id(input).expect("input").clone();
    apply(
        &mut engine,
        CoreCommand::SetInputTextField {
            id: input,
            field_name: "Headline".to_owned(),
            value: "Breaking".to_owned(),
        },
    );
    apply(
        &mut engine,
        CoreCommand::SetInputImageField {
            id: input,
            field_name: "Logo".to_owned(),
            path: "logo.png".to_owned(),
        },
    );
    apply(
        &mut engine,
        CoreCommand::SetInputColorField {
            id: input,
            field_name: "Accent".to_owned(),
            rgba: [1, 2, 3, 4],
        },
    );
    let fields = record(&engine).dynamic_fields;
    assert_eq!(
        fields.text.get("Headline").map(String::as_str),
        Some("Breaking")
    );
    assert_eq!(
        fields.image.get("Logo").map(String::as_str),
        Some("logo.png")
    );
    assert_eq!(fields.color.get("Accent"), Some(&[1, 2, 3, 4]));
    assert_noop(
        &mut engine,
        CoreCommand::SetInputTextField {
            id: input,
            field_name: "Headline".to_owned(),
            value: "Breaking".to_owned(),
        },
    );
    let err = reject(
        &mut engine,
        CoreCommand::SetInputTextField {
            id: input,
            field_name: "  ".to_owned(),
            value: "x".to_owned(),
        },
    );
    assert!(matches!(
        err,
        CoreError::InvalidParameter {
            field: "field_name",
            ..
        }
    ));
}

#[test]
fn invalid_crop_rects_are_rejected_without_mutation() {
    let mut engine = engine();
    let parent = add_color(&mut engine, 1, "Parent");
    let source = add_color(&mut engine, 2, "Source");
    apply(
        &mut engine,
        set_layer(parent, LayerSlot::L1, Some(LayerConfig::new(source))),
    );
    let crop = |left, top, right, bottom| CropRect {
        left,
        top,
        right,
        bottom,
    };
    let cases = [
        (crop(0.5, 0.0, 0.5, 0.0), CoreError::InvalidCropRect),
        (crop(0.6, 0.0, 0.45, 0.0), CoreError::InvalidCropRect),
        (crop(0.0, 0.7, 0.0, 0.5), CoreError::InvalidCropRect),
        (crop(-0.1, 0.0, 0.0, 0.0), CoreError::InvalidCropRect),
        (crop(0.0, 0.9995, 0.0, 0.0), CoreError::InvalidCropRect),
        (
            crop(f32::NAN, 0.0, 0.0, 0.0),
            CoreError::NonFiniteFloat { field: "crop.left" },
        ),
        (
            crop(0.0, 0.0, f32::INFINITY, 0.0),
            CoreError::NonFiniteFloat {
                field: "crop.right",
            },
        ),
        (
            crop(0.0, 0.0, 0.0, f32::NEG_INFINITY),
            CoreError::NonFiniteFloat {
                field: "crop.bottom",
            },
        ),
    ];
    for (crop, expected) in cases {
        assert_rejected(
            &mut engine,
            CoreCommand::SetInputCrop { id: parent, crop },
            &expected,
        );
        assert_rejected(
            &mut engine,
            CoreCommand::SetLayerCrop {
                parent,
                layer_slot: LayerSlot::L1,
                crop,
            },
            &expected,
        );
        let layer = LayerConfig {
            crop,
            ..LayerConfig::new(source)
        };
        assert_rejected(
            &mut engine,
            set_layer(parent, LayerSlot::L2, Some(layer)),
            &expected,
        );
    }
    // Edges exactly at the documented maximum are accepted.
    apply(
        &mut engine,
        CoreCommand::SetInputCrop {
            id: parent,
            crop: crop(0.999, 0.0, 0.0, 0.0),
        },
    );
}

#[test]
fn non_finite_and_out_of_range_floats_are_rejected_everywhere() {
    let mut engine = engine();
    let parent = add_color(&mut engine, 1, "Parent");
    let source = add_color(&mut engine, 2, "Source");
    let nan_transform = Transform2D3D {
        pan_x: f32::NAN,
        ..Transform2D3D::default()
    };
    let inf_transform = Transform2D3D {
        zoom_y: f32::INFINITY,
        ..Transform2D3D::default()
    };
    let wide_transform = Transform2D3D {
        pan_x: 5.0,
        ..Transform2D3D::default()
    };
    let finite = |field| CoreError::NonFiniteFloat { field };
    assert_rejected(
        &mut engine,
        CoreCommand::SetInputTransform {
            id: parent,
            transform: nan_transform,
        },
        &finite("pan_x"),
    );
    assert_rejected(
        &mut engine,
        CoreCommand::SetInputTransform {
            id: parent,
            transform: inf_transform,
        },
        &finite("zoom_y"),
    );
    let err = reject(
        &mut engine,
        CoreCommand::SetInputTransform {
            id: parent,
            transform: wide_transform,
        },
    );
    assert!(matches!(
        err,
        CoreError::InvalidParameter { field: "pan_x", .. }
    ));

    let layer_cases = [
        (
            LayerConfig {
                opacity: f32::NAN,
                ..LayerConfig::new(source)
            },
            finite("opacity"),
        ),
        (
            LayerConfig {
                transform: inf_transform,
                ..LayerConfig::new(source)
            },
            finite("zoom_y"),
        ),
        (
            LayerConfig {
                border: BorderConfig {
                    thickness_px: f32::INFINITY,
                    ..BorderConfig::default()
                },
                ..LayerConfig::new(source)
            },
            finite("border.thickness_px"),
        ),
        (
            LayerConfig {
                border: BorderConfig {
                    corner_radius_px: f32::NAN,
                    ..BorderConfig::default()
                },
                ..LayerConfig::new(source)
            },
            finite("border.corner_radius_px"),
        ),
    ];
    for (layer, expected) in layer_cases {
        assert_rejected(
            &mut engine,
            set_layer(parent, LayerSlot::L1, Some(layer)),
            &expected,
        );
    }
    let opaque = LayerConfig {
        opacity: 1.5,
        ..LayerConfig::new(source)
    };
    let err = reject(&mut engine, set_layer(parent, LayerSlot::L1, Some(opaque)));
    assert!(matches!(
        err,
        CoreError::InvalidParameter {
            field: "opacity",
            ..
        }
    ));
}

#[test]
fn non_finite_keyer_and_grading_values_are_rejected() {
    let mut engine = engine();
    let parent = add_color(&mut engine, 1, "Parent");
    let source = add_color(&mut engine, 2, "Source");
    let finite = |field| CoreError::NonFiniteFloat { field };
    let nan_transform = Transform2D3D {
        pan_x: f32::NAN,
        ..Transform2D3D::default()
    };
    let chroma = ChromaKeyConfig {
        similarity: f32::NAN,
        ..ChromaKeyConfig::default()
    };
    assert_rejected(
        &mut engine,
        CoreCommand::SetInputChromaKey {
            id: parent,
            config: chroma,
        },
        &finite("chroma_key.similarity"),
    );
    let luma = LumaKeyConfig {
        threshold_max: f32::NEG_INFINITY,
        ..LumaKeyConfig::default()
    };
    assert_rejected(
        &mut engine,
        CoreCommand::SetInputLumaKey {
            id: parent,
            config: luma,
        },
        &finite("luma_key.threshold_max"),
    );
    let gamma = ColorCorrectionConfig {
        gamma: [1.0, f32::NAN, 1.0],
        ..ColorCorrectionConfig::default()
    };
    assert_rejected(
        &mut engine,
        CoreCommand::SetInputColorCorrection {
            id: parent,
            config: gamma,
        },
        &finite("color_correction.gamma"),
    );
    let hue = ColorCorrectionConfig {
        hue_deg: f32::INFINITY,
        ..ColorCorrectionConfig::default()
    };
    assert_rejected(
        &mut engine,
        CoreCommand::SetInputColorCorrection {
            id: parent,
            config: hue,
        },
        &finite("color_correction.hue_deg"),
    );
    apply(
        &mut engine,
        set_layer(parent, LayerSlot::L1, Some(LayerConfig::new(source))),
    );
    assert_rejected(
        &mut engine,
        CoreCommand::SetLayerTransform {
            parent,
            layer_slot: LayerSlot::L1,
            transform: nan_transform,
        },
        &finite("pan_x"),
    );
}

#[test]
fn direct_self_cycles_are_rejected() {
    let mut engine = engine();
    let a = add_color(&mut engine, 1, "A");
    assert_rejected(
        &mut engine,
        set_layer(a, LayerSlot::L1, Some(LayerConfig::new(a))),
        &CoreError::LayerCycleDetected {
            parent: a,
            target: a,
        },
    );
    assert_rejected(
        &mut engine,
        set_layer(a, LayerSlot::L5, Some(hidden(a))),
        &CoreError::LayerCycleDetected {
            parent: a,
            target: a,
        },
    );
    let selfish = id(2);
    assert_rejected(
        &mut engine,
        add_cmd(
            selfish,
            "Self",
            InputSourceConfig::Virtual {
                source_input: selfish,
            },
        ),
        &CoreError::LayerCycleDetected {
            parent: selfish,
            target: selfish,
        },
    );
    assert_rejected(
        &mut engine,
        add_cmd(
            id(3),
            "Ghost",
            InputSourceConfig::Virtual {
                source_input: id(99),
            },
        ),
        &CoreError::InputNotFound(id(99)),
    );
}

#[test]
fn three_hop_cycles_are_rejected_even_through_hidden_layers() {
    let mut engine = engine();
    let a = add_color(&mut engine, 1, "A");
    let b = add_color(&mut engine, 2, "B");
    let c = add_color(&mut engine, 3, "C");
    apply(&mut engine, set_layer(a, LayerSlot::L1, Some(hidden(b))));
    apply(&mut engine, set_layer(b, LayerSlot::L2, Some(hidden(c))));
    for layer in [LayerConfig::new(a), hidden(a)] {
        assert_rejected(
            &mut engine,
            set_layer(c, LayerSlot::L3, Some(layer)),
            &CoreError::LayerCycleDetected {
                parent: c,
                target: a,
            },
        );
    }
    assert_rejected(
        &mut engine,
        set_layer(b, LayerSlot::L9, Some(LayerConfig::new(a))),
        &CoreError::LayerCycleDetected {
            parent: b,
            target: a,
        },
    );
    // A diamond (shared descendant without a back edge) is fine.
    apply(
        &mut engine,
        set_layer(a, LayerSlot::L2, Some(LayerConfig::new(c))),
    );
}

#[test]
fn mixed_layer_and_virtual_cycles_are_rejected() {
    let mut engine = engine();
    let c = add_color(&mut engine, 1, "C");
    let b = add(
        &mut engine,
        id(2),
        "B",
        InputSourceConfig::Virtual { source_input: c },
    );
    let a = add_color(&mut engine, 3, "A");
    apply(
        &mut engine,
        set_layer(a, LayerSlot::L1, Some(LayerConfig::new(b))),
    );
    assert_rejected(
        &mut engine,
        set_layer(c, LayerSlot::L1, Some(LayerConfig::new(a))),
        &CoreError::LayerCycleDetected {
            parent: c,
            target: a,
        },
    );
    assert_rejected(
        &mut engine,
        set_layer(c, LayerSlot::L4, Some(hidden(b))),
        &CoreError::LayerCycleDetected {
            parent: c,
            target: b,
        },
    );
    // A virtual of the top of the chain is acyclic.
    add(
        &mut engine,
        id(4),
        "D",
        InputSourceConfig::Virtual { source_input: a },
    );
}

#[test]
fn removing_a_layer_source_clears_only_its_slots() {
    let mut engine = engine();
    let parent = add_color(&mut engine, 1, "Parent");
    let gone = add_color(&mut engine, 2, "Gone");
    let kept = add_color(&mut engine, 3, "Kept");
    apply(
        &mut engine,
        set_layer(parent, LayerSlot::L1, Some(LayerConfig::new(gone))),
    );
    apply(
        &mut engine,
        set_layer(parent, LayerSlot::L3, Some(hidden(kept))),
    );
    apply(
        &mut engine,
        set_layer(parent, LayerSlot::L10, Some(hidden(gone))),
    );
    apply(
        &mut engine,
        set_layer(kept, LayerSlot::L2, Some(LayerConfig::new(gone))),
    );

    let outcome = apply(&mut engine, CoreCommand::RemoveInput { id: gone });
    assert!(has_event(
        &outcome,
        &StudioEventKind::InputUpdated { id: parent }
    ));
    assert!(has_event(
        &outcome,
        &StudioEventKind::InputUpdated { id: kept }
    ));
    assert!(layer_of(&engine, parent, LayerSlot::L1).is_none());
    assert!(layer_of(&engine, parent, LayerSlot::L10).is_none());
    assert_eq!(layer_of(&engine, parent, LayerSlot::L3), Some(hidden(kept)));
    assert!(
        engine
            .state()
            .input_by_id(kept)
            .expect("kept")
            .layers
            .is_empty()
    );
}
