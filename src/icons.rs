//! Embedded frame icons used by GPUI; matching strokes at small sizes.

use gpui::{AssetSource, Result, SharedString};
use std::borrow::Cow;

/// Supplies fixed compile-time icons without network or filesystem lookups.
pub struct Icons;

/// All valid SVGs, keyed by their path in GPUI's asset cache.
const ASSETS: &[(&str, &[u8])] = &[
    (
        "icons/settings.svg",
        include_bytes!("../assets/icons/settings.svg"),
    ),
    (
        "icons/terminal.svg",
        include_bytes!("../assets/icons/terminal.svg"),
    ),
    ("icons/plus.svg", include_bytes!("../assets/icons/plus.svg")),
    (
        "icons/close.svg",
        include_bytes!("../assets/icons/close.svg"),
    ),
    (
        "icons/minimize.svg",
        include_bytes!("../assets/icons/minimize.svg"),
    ),
    (
        "icons/maximize.svg",
        include_bytes!("../assets/icons/maximize.svg"),
    ),
    (
        "icons/restore.svg",
        include_bytes!("../assets/icons/restore.svg"),
    ),
    (
        "icons/search.svg",
        include_bytes!("../assets/icons/search.svg"),
    ),
    (
        "icons/palette.svg",
        include_bytes!("../assets/icons/palette.svg"),
    ),
];

impl AssetSource for Icons {
    /// Look up an exact asset path; return no bytes for unknown paths.
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(ASSETS
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    /// Return all embedded icon paths below a prefix such as `icons/`.
    fn list(&self, prefix: &str) -> Result<Vec<SharedString>> {
        Ok(ASSETS
            .iter()
            .filter(|(name, _)| name.starts_with(prefix))
            .map(|(name, _)| SharedString::from(*name))
            .collect())
    }
}
