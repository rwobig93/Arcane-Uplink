//! The label and value rows of the inventory detail dialog.

use uplink_proto::installs::{InstallScope, PackageRecord};

use super::inventory_filter::effective_install_date;
use super::size::size_cell;
use super::source_labels::source_label;
use crate::format::time::format_absolute;

/// Extra keys shown under a friendly label, in display order.
const EXTRA_FIELDS: [(&str, &str); 8] = [
    ("arch", "Architecture"),
    ("branch", "Branch"),
    ("channel", "Channel"),
    ("revision", "Revision"),
    ("repository", "Repository"),
    ("origin", "Origin"),
    ("msix_family_name", "Package family name"),
    ("winget_id", "winget id"),
];

fn registry_root_label(root: &str) -> &str {
    match root {
        "hklm" => "HKLM",
        "hkcu" => "HKCU",
        other => other,
    }
}

fn date(ms: i64) -> String {
    format_absolute(u64::try_from(ms).unwrap_or(0))
}

/// Everything known about a package as label and value pairs in display order. Empty values and
/// unremarkable flags are left out.
pub fn package_fields(record: &PackageRecord) -> Vec<(String, String)> {
    let pair = |label: &str, value: String| (label.to_owned(), value);
    let attributions = record
        .attributions
        .iter()
        .map(|a| source_label(a).to_owned())
        .collect::<Vec<_>>()
        .join(", ");
    let scope = match &record.scope {
        InstallScope::System => "System".to_owned(),
        InstallScope::User { user } => format!("User: {user}"),
    };
    let installed = effective_install_date(record)
        .map(|(ms, noticed)| {
            if noticed {
                format!("{} (first noticed by the agent)", date(ms))
            } else {
                date(ms)
            }
        })
        .unwrap_or_default();
    let size = if record.size_bytes.is_some() {
        size_cell(record)
    } else {
        String::new()
    };
    let extra = |key: &str| record.extra.get(key).cloned().unwrap_or_default();
    let registry_key = match record.extra.get("registry_key") {
        Some(key) => match record.extra.get("registry_root") {
            Some(root) => format!("{key} ({})", registry_root_label(root)),
            None => key.clone(),
        },
        None => String::new(),
    };

    let mut rows = vec![
        pair("Name", record.name.clone()),
        pair("Version", record.version.clone().unwrap_or_default()),
        pair("Publisher", record.publisher.clone().unwrap_or_default()),
        pair("Source", source_label(&record.source).to_owned()),
        pair("Also seen via", attributions),
        pair("Scope", scope),
        pair(
            "Install location",
            record.install_location.clone().unwrap_or_default(),
        ),
        pair("Installed", installed),
        pair(
            "Last updated",
            record.last_updated_unix_ms.map(date).unwrap_or_default(),
        ),
        pair("Size", size),
    ];
    rows.extend(
        EXTRA_FIELDS
            .iter()
            .map(|(key, label)| pair(label, extra(key))),
    );
    rows.extend([
        pair("Uninstall command", extra("uninstall_string")),
        pair("Registry key", registry_key),
        pair("Package key", record.key.0.clone()),
        pair(
            "Hidden",
            if record.hidden {
                "Yes".into()
            } else {
                String::new()
            },
        ),
        pair(
            "Managed",
            if record.managed {
                String::new()
            } else {
                "No (detected heuristically)".into()
            },
        ),
    ]);
    rows.into_iter().filter(|(_, v)| !v.is_empty()).collect()
}

#[cfg(test)]
mod tests {
    use uplink_proto::installs::PackageSourceKind;

    use super::*;
    use crate::features::installs::lib::fixtures::package;

    fn value(record: &PackageRecord, label: &str) -> Option<String> {
        package_fields(record)
            .into_iter()
            .find(|(l, _)| l == label)
            .map(|(_, v)| v)
    }

    #[test]
    fn a_registry_record_lists_its_uninstall_command_and_key() {
        let mut record = package("Widget");
        record.source = PackageSourceKind::WindowsRegistry;
        record
            .extra
            .insert("uninstall_string".into(), "msiexec /x {ABC}".into());
        record.extra.insert("registry_key".into(), "{ABC}".into());
        record.extra.insert("registry_root".into(), "hklm".into());
        assert_eq!(
            value(&record, "Uninstall command").as_deref(),
            Some("msiexec /x {ABC}")
        );
        assert_eq!(
            value(&record, "Registry key").as_deref(),
            Some("{ABC} (HKLM)")
        );
    }

    #[test]
    fn a_dpkg_record_lists_its_architecture() {
        let mut record = package("curl");
        record.extra.insert("arch".into(), "amd64".into());
        assert_eq!(value(&record, "Architecture").as_deref(), Some("amd64"));
        assert_eq!(value(&record, "Uninstall command"), None);
    }

    #[test]
    fn an_msix_record_lists_its_family_name() {
        let mut record = package("App");
        record.source = PackageSourceKind::Msix;
        record
            .extra
            .insert("msix_family_name".into(), "App_abcd".into());
        assert_eq!(
            value(&record, "Package family name").as_deref(),
            Some("App_abcd")
        );
    }

    #[test]
    fn empty_values_and_usual_flags_are_omitted() {
        let mut record = package("Widget");
        record.publisher = Some(String::new());
        let rows = package_fields(&record);
        assert!(rows.iter().all(|(_, v)| !v.is_empty()));
        for absent in [
            "Publisher",
            "Hidden",
            "Managed",
            "Size",
            "Installed",
            "Last updated",
        ] {
            assert!(!rows.iter().any(|(l, _)| l == absent), "{absent}");
        }
        record.hidden = true;
        record.managed = false;
        assert_eq!(value(&record, "Hidden").as_deref(), Some("Yes"));
        assert!(value(&record, "Managed").is_some());
    }

    #[test]
    fn dates_attributions_and_scope_are_shown() {
        let mut record = package("Widget");
        record.attributions = vec![PackageSourceKind::Winget];
        record.scope = InstallScope::User {
            user: "rick".into(),
        };
        record.first_noticed_unix_ms = Some(1_700_000_000_000);
        record.last_updated_unix_ms = Some(1_700_000_100_000);
        assert_eq!(value(&record, "Also seen via").as_deref(), Some("winget"));
        assert_eq!(value(&record, "Scope").as_deref(), Some("User: rick"));
        assert!(value(&record, "Installed")
            .unwrap()
            .ends_with("(first noticed by the agent)"));
        assert!(value(&record, "Last updated").is_some());
        record.installed_at_unix_ms = Some(1_600_000_000_000);
        assert!(!value(&record, "Installed")
            .unwrap()
            .contains("first noticed"));
    }
}
