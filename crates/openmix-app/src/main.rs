//! Main OpenMix desktop application entrypoint.

use openmix_api::ApiConfig;
use openmix_core::{MixId, ProductionSettings, StudioEngine};
use openmix_ui::StudioLayout;

fn main() {
    let engine = StudioEngine::new(ProductionSettings::default());
    let main_mix = engine.state().mix(MixId::Main);
    let api = ApiConfig::default();
    let layout = StudioLayout::default();

    println!(
        "OpenMix bootstrap ready | program={:?} preview={:?} api_http={} layout={:?}",
        main_mix.program, main_mix.preview, api.http_port, layout
    );
}
