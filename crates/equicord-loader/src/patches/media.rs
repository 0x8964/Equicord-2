use crate::api::settings_model;
use crate::utils::image::Image;

use super::{
    alt_krisp_switch, block_krisp, limitless_screenshare, never_pause_previews, no_mosaic, streaming_codec_disabler,
    volume_booster,
};

struct Feature {
    name: &'static str,
    install: fn(&Image) -> Vec<String>,
}

const FEATURES: &[Feature] = &[
    Feature {
        name: "LimitlessScreenshare",
        install: |image| vec![limitless_screenshare::install(image)],
    },
    Feature {
        name: "StreamingCodecDisabler",
        install: |image| vec![streaming_codec_disabler::install(image)],
    },
    Feature {
        name: "VolumeBooster",
        install: |image| vec![volume_booster::install(image)],
    },
    Feature {
        name: "BlockKrisp",
        install: |image| vec![block_krisp::install(image)],
    },
    Feature {
        name: "NoMosaic",
        install: |image| vec![no_mosaic::install(image)],
    },
    Feature {
        name: "NeverPausePreviews",
        install: never_pause_previews::install,
    },
    Feature {
        name: "AltKrispSwitch",
        install: |image| vec![alt_krisp_switch::install(image)],
    },
];

pub(crate) fn requires_restart(name: &str) -> bool {
    FEATURES.iter().any(|feature| feature.name == name)
}

fn enabled() -> impl Iterator<Item = &'static Feature> {
    FEATURES
        .iter()
        .filter(|feature| settings_model::get_or(&format!("plugins.{}.enabled", feature.name), false))
}

pub(crate) fn install(image: &Image) -> Vec<String> {
    enabled().flat_map(|feature| (feature.install)(image)).collect()
}

#[test]
fn enabling_volume_and_preview_images_leaves_the_video_and_krisp_hooks_uninstalled() {
    let _home = settings_model::tests::Home::new("media-isolation");
    settings_model::set("plugins.VolumeBooster.enabled", true);
    settings_model::set("plugins.BiggerStreamPreview.enabled", true);
    assert_eq!(
        enabled().map(|feature| feature.name).collect::<Vec<_>>(),
        ["VolumeBooster"]
    );
    assert!(requires_restart("NeverPausePreviews"));
    assert!(!requires_restart("BiggerStreamPreview"));
    settings_model::set("plugins.VolumeBooster.enabled", false);
    assert_eq!(enabled().count(), 0);
}
