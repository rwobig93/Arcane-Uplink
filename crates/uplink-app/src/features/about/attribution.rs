//! Third-party material shipped in or used by the app, with the attribution each licence asks
//! for. Every file under the bundled `assets/` tree (except the app's own themes) must be
//! claimed by an entry's `assets` prefixes; a test enforces it so a new font, icon or map file
//! cannot ship without a visible credit.

/// DB-IP Lite attribution the CC BY 4.0 licence requires to stay visible. Mirrors
/// `DBIP_ATTRIBUTION_TEXT` in `uplink-enrich`; a test keeps the two identical.
pub const DBIP_ATTRIBUTION_TEXT: &str = "IP Geolocation by DB-IP (https://db-ip.com), CC BY 4.0";

/// Link target of [`DBIP_ATTRIBUTION_TEXT`], the `href` of `DBIP_ATTRIBUTION_HTML`.
pub const DBIP_ATTRIBUTION_URL: &str = "https://db-ip.com";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attribution {
    pub name: &'static str,
    pub used_for: &'static str,
    pub license: &'static str,
    pub url: &'static str,
    /// Path prefixes under the bundled `assets/` directory this entry covers.
    pub assets: &'static [&'static str],
    /// Licence text shipped next to the asset, relative to `assets/`.
    pub license_file: Option<&'static str>,
}

pub const ATTRIBUTIONS: &[Attribution] = &[
    Attribution {
        name: "Inter",
        used_for: "Interface font",
        license: "SIL Open Font License 1.1",
        url: "https://github.com/rsms/inter",
        assets: &["fonts/Inter", "fonts/OFL-Inter"],
        license_file: Some("fonts/OFL-Inter.txt"),
    },
    Attribution {
        name: "JetBrains Mono",
        used_for: "Monospace font",
        license: "SIL Open Font License 1.1",
        url: "https://github.com/JetBrains/JetBrainsMono",
        assets: &["fonts/JetBrainsMono", "fonts/OFL-JetBrainsMono"],
        license_file: Some("fonts/OFL-JetBrainsMono.txt"),
    },
    Attribution {
        name: "Orbitron",
        used_for: "Display font",
        license: "SIL Open Font License 1.1",
        url: "https://github.com/theleagueof/orbitron",
        assets: &["fonts/Orbitron", "fonts/OFL-Orbitron"],
        license_file: Some("fonts/OFL-Orbitron.txt"),
    },
    Attribution {
        name: "Lucide",
        used_for: "Icon font",
        license: "ISC, with MIT for icons derived from Feather",
        url: "https://lucide.dev",
        assets: &["fonts/Lucide", "fonts/LICENSE-Lucide"],
        license_file: Some("fonts/LICENSE-Lucide.txt"),
    },
    Attribution {
        name: "Arcane Uplink icon",
        used_for: "Application and tray icon",
        license: "MIT, part of this project",
        url: "https://gitlab.wobig.tech/applications/arcane-uplink",
        assets: &["icons/"],
        license_file: None,
    },
    Attribution {
        name: "Natural Earth",
        used_for: "World map country outlines",
        license: "Public domain",
        url: "https://www.naturalearthdata.com",
        assets: &["map/"],
        license_file: None,
    },
    Attribution {
        name: "world-atlas",
        used_for: "World map topology packaging of Natural Earth data",
        license: "ISC",
        url: "https://github.com/topojson/world-atlas",
        assets: &["map/"],
        license_file: Some("map/LICENSE-world-atlas.txt"),
    },
];

impl Attribution {
    /// Whether this entry claims the asset at `relative_path` (forward slashes, under `assets/`).
    pub fn covers(&self, relative_path: &str) -> bool {
        self.assets
            .iter()
            .any(|prefix| relative_path.starts_with(prefix))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::*;

    fn assets_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("assets")
    }

    fn collect_files(dir: &Path, root: &Path, out: &mut Vec<String>) {
        for entry in fs::read_dir(dir).expect("assets directory is readable") {
            let path = entry.expect("directory entry").path();
            if path.is_dir() {
                collect_files(&path, root, out);
            } else {
                let relative = path.strip_prefix(root).expect("inside assets");
                out.push(relative.to_string_lossy().replace('\\', "/"));
            }
        }
    }

    fn bundled_assets() -> Vec<String> {
        let root = assets_dir();
        let mut files = Vec::new();
        collect_files(&root, &root, &mut files);
        // The app's own theme definitions are not third-party material.
        files.retain(|file| !file.starts_with("themes/"));
        files
    }

    #[test]
    fn every_bundled_asset_and_licence_is_credited() {
        let uncredited: Vec<_> = bundled_assets()
            .into_iter()
            .filter(|file| !ATTRIBUTIONS.iter().any(|entry| entry.covers(file)))
            .collect();
        assert!(
            uncredited.is_empty(),
            "bundled assets without an attribution entry: {uncredited:?}"
        );
    }

    #[test]
    fn every_font_has_its_licence_text_listed() {
        let files = bundled_assets();
        for font in files
            .iter()
            .filter(|f| f.ends_with(".ttf") || f.ends_with(".otf"))
        {
            let entry = ATTRIBUTIONS
                .iter()
                .find(|entry| entry.covers(font))
                .unwrap_or_else(|| panic!("{font} has no attribution entry"));
            let licence = entry
                .license_file
                .unwrap_or_else(|| panic!("{} lists no licence file", entry.name));
            assert!(
                files.iter().any(|f| f == licence),
                "{licence} is listed for {} but not bundled",
                entry.name
            );
        }
    }

    #[test]
    fn listed_licence_files_exist() {
        let files = bundled_assets();
        for licence in ATTRIBUTIONS.iter().filter_map(|entry| entry.license_file) {
            assert!(files.iter().any(|f| f == licence), "{licence} is missing");
        }
    }

    #[test]
    fn bundled_font_families_are_all_credited() {
        for family in ["Inter", "JetBrains Mono", "Orbitron"] {
            assert!(
                ATTRIBUTIONS.iter().any(|entry| entry.name == family),
                "{family}"
            );
        }
    }

    #[test]
    fn entries_have_complete_text() {
        for entry in ATTRIBUTIONS {
            assert!(
                !entry.name.is_empty() && !entry.license.is_empty(),
                "{entry:?}"
            );
            assert!(entry.url.starts_with("https://"), "{entry:?}");
            assert!(!entry.assets.is_empty(), "{entry:?}");
        }
    }

    #[test]
    fn dbip_attribution_matches_the_enrich_crate() {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../uplink-enrich/src/geoip.rs");
        let source = fs::read_to_string(&source).expect("uplink-enrich geoip source");
        let text = source
            .split("pub const DBIP_ATTRIBUTION_TEXT: &str = \"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .expect("DBIP_ATTRIBUTION_TEXT in uplink-enrich");
        assert_eq!(DBIP_ATTRIBUTION_TEXT, text);
        let href = source
            .split("pub const DBIP_ATTRIBUTION_HTML")
            .nth(1)
            .and_then(|rest| rest.split("<a href=\"").nth(1))
            .and_then(|rest| rest.split('"').next())
            .expect("DBIP_ATTRIBUTION_HTML in uplink-enrich");
        assert_eq!(DBIP_ATTRIBUTION_URL, href);
    }
}
