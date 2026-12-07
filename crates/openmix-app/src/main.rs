//! Main OpenMix desktop application entrypoint.

use openmix_api::ApiConfig;
use openmix_core::{InputId, SwitcherState};
use openmix_ui::StudioLayout;

fn main() {
    let mut switcher = SwitcherState {
        program: Some(InputId(1)),
        preview: Some(InputId(2)),
    };
    switcher.cut();
    let api = ApiConfig::default();
    let layout = StudioLayout::default();

    println!(
        "OpenMix bootstrap ready | program={:?} preview={:?} api_http={} layout={:?}",
        switcher.program, switcher.preview, api.http_port, layout
    );
}
