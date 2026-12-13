//! Registry-based Uninstall inventory: `HKLM\...\Uninstall`,
//! `HKLM\...\WOW6432Node\...\Uninstall`, `HKCU\...\Uninstall` and, when
//! privileged, other logged-on users' `HKU\<SID>\...\Uninstall` hives.
//!
//! Parsing raw registry values into [`PackageRecord`]s ([`parse_entry`]) is
//! kept pure and separate from the live registry reads
//! ([`RegistryEnumerator`]) so the diff/hide logic is unit-testable from
//! fixtures without a real registry (see `tests/fixtures/installs/windows`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use tokio::sync::Notify;
use uplink_proto::installs::{
    InstallScope, PackageKey, PackageRecord, PackageSourceKind, SourceAvailability, SourceStatus,
};

use crate::error::SourceError;
use crate::installs::common::identity::MSI_UPGRADE_CODE_KEY;
use crate::installs::common::{ChangeStrategy, PackageIdentity, PackageSource};

use super::watcher::RegistryWatcher;

/// Path (relative to the hive root) of the standard Uninstall key.
pub const UNINSTALL_SUBPATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
/// Path of the WOW64-redirected Uninstall key on a 64-bit HKLM.
pub const WOW6432_UNINSTALL_SUBPATH: &str =
    r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall";

/// Which registry root/view an entry was read from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum RegistryRoot {
    /// `HKLM\...\Uninstall` (native 64-bit view).
    LocalMachine,
    /// `HKLM\...\WOW6432Node\...\Uninstall` (32-bit apps on 64-bit Windows).
    LocalMachineWow6432,
    /// `HKCU\...\Uninstall` (the current user).
    CurrentUser,
    /// `HKU\<sid>\...\Uninstall` for another logged-on user (agent-only).
    OtherUser(String),
}

impl RegistryRoot {
    pub fn label(&self) -> &'static str {
        match self {
            RegistryRoot::LocalMachine => "hklm",
            RegistryRoot::LocalMachineWow6432 => "hklm_wow6432",
            RegistryRoot::CurrentUser => "hkcu",
            RegistryRoot::OtherUser(_) => "hku",
        }
    }
}

/// Raw values read from one `...\Uninstall\<key>` subkey, before
/// interpretation. Field names mirror the registry value names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawUninstallEntry {
    pub key_name: String,
    pub display_name: Option<String>,
    pub display_version: Option<String>,
    pub publisher: Option<String>,
    pub install_date: Option<String>,
    pub install_location: Option<String>,
    pub uninstall_string: Option<String>,
    pub windows_installer: Option<u32>,
    pub system_component: Option<u32>,
    pub parent_key_name: Option<String>,
    /// `EstimatedSize` DWORD, in KiB.
    pub estimated_size: Option<u32>,
    /// MSI `UpgradeCode` of this ProductCode, from [`MsiUpgradeIndex`]
    /// (not an Uninstall value).
    pub upgrade_code: Option<String>,
}

/// Interprets one raw Uninstall subkey as a [`PackageRecord`]. Returns `None`
/// for entries with no (or blank) `DisplayName` - these are not
/// user-visible installs (e.g. bare hotfix/component keys).
pub fn parse_entry(root: &RegistryRoot, raw: &RawUninstallEntry) -> Option<PackageRecord> {
    let name = raw.display_name.as_deref()?.trim();
    if name.is_empty() {
        return None;
    }

    let key = if raw.windows_installer == Some(1) && is_product_code(&raw.key_name) {
        PackageKey::product_code(&raw.key_name)
    } else {
        PackageKey::name_publisher(name, raw.publisher.as_deref())
    };

    let mut record = PackageRecord::new(key, name, PackageSourceKind::WindowsRegistry);
    record.version = raw.display_version.clone();
    record.publisher = raw.publisher.clone();
    record.install_location = raw.install_location.clone();
    record.size_bytes = raw.estimated_size.map(|kib| u64::from(kib) * 1024);
    record.installed_at_unix_ms = raw
        .install_date
        .as_deref()
        .and_then(parse_yyyymmdd_to_unix_ms);
    record.scope = match root {
        RegistryRoot::LocalMachine | RegistryRoot::LocalMachineWow6432 => InstallScope::System,
        RegistryRoot::CurrentUser => InstallScope::User {
            user: "current".into(),
        },
        RegistryRoot::OtherUser(sid) => InstallScope::User { user: sid.clone() },
    };
    // Hidden: `SystemComponent=1` (OS/runtime plumbing) or `ParentKeyName`
    // present (an update sub-entry of another product).
    record.hidden = raw.system_component == Some(1) || raw.parent_key_name.is_some();
    record
        .extra
        .insert("registry_root".into(), root.label().into());
    record
        .extra
        .insert("registry_key".into(), raw.key_name.clone());
    if let Some(uninstall_string) = &raw.uninstall_string {
        record
            .extra
            .insert("uninstall_string".into(), uninstall_string.clone());
    }
    if let Some(parent) = &raw.parent_key_name {
        record
            .extra
            .insert("parent_key_name".into(), parent.clone());
    }
    if let Some(windows_installer) = raw.windows_installer {
        record
            .extra
            .insert("windows_installer".into(), windows_installer.to_string());
    }
    if let Some(upgrade_code) = &raw.upgrade_code {
        record
            .extra
            .insert(MSI_UPGRADE_CODE_KEY.into(), upgrade_code.clone());
    }
    PackageIdentity::attach(&mut record);
    Some(record)
}

/// Parses `.reg`-export-format text (`REGEDIT4`/`Windows Registry Editor
/// Version 5.00`, `[key]` sections, `"name"="string"` /
/// `"name"=dword:hhhhhhhh` values) into one [`RawUninstallEntry`] per
/// section, with the root its path names (`HKEY_CURRENT_USER`, a
/// `WOW6432Node` path, else HKLM). Test-only: it builds realistic,
/// human-readable fixtures under `tests/fixtures/installs/windows/` for
/// [`parse_entry`] without a live registry; production reads go through
/// [`RegistrySource`] instead.
#[cfg(test)]
fn parse_reg_export(text: &str) -> Vec<(RegistryRoot, RawUninstallEntry)> {
    let mut entries = Vec::new();
    let mut current: Option<(RegistryRoot, RawUninstallEntry)> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        if let Some(path) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            if let Some(entry) = current.take() {
                entries.push(entry);
            }
            let key_name = path.rsplit('\\').next().unwrap_or(path).to_string();
            let root = if path.starts_with("HKEY_CURRENT_USER") {
                RegistryRoot::CurrentUser
            } else if path.to_ascii_lowercase().contains(r"\wow6432node\") {
                RegistryRoot::LocalMachineWow6432
            } else {
                RegistryRoot::LocalMachine
            };
            current = Some((
                root,
                RawUninstallEntry {
                    key_name,
                    ..Default::default()
                },
            ));
            continue;
        }
        let Some((_, entry)) = current.as_mut() else {
            continue; // header line before the first `[key]` section
        };
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        let name = name.trim().trim_matches('"');
        let value = value.trim();
        let string_value = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .map(|v| v.replace("\\\\", "\\"));
        let dword_value = value
            .strip_prefix("dword:")
            .and_then(|v| u32::from_str_radix(v, 16).ok());
        match name {
            "DisplayName" => entry.display_name = string_value,
            "DisplayVersion" => entry.display_version = string_value,
            "Publisher" => entry.publisher = string_value,
            "InstallDate" => entry.install_date = string_value,
            "InstallLocation" => entry.install_location = string_value,
            "UninstallString" => entry.uninstall_string = string_value,
            "ParentKeyName" => entry.parent_key_name = string_value,
            "WindowsInstaller" => entry.windows_installer = dword_value,
            "SystemComponent" => entry.system_component = dword_value,
            "EstimatedSize" => entry.estimated_size = dword_value,
            // Not an Uninstall value: fixtures state the code the live read
            // would find in `MsiUpgradeIndex`.
            "UpgradeCode" => entry.upgrade_code = string_value,
            _ => {}
        }
    }
    if let Some(entry) = current.take() {
        entries.push(entry);
    }
    entries
}

/// Whether `key_name` looks like an MSI `ProductCode` GUID
/// (`{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}`).
fn is_product_code(key_name: &str) -> bool {
    crate::installs::common::identity::is_braced_guid(key_name)
}

/// Windows Installer's own registration index: under
/// `...\Installer\UpgradeCodes\<packed UpgradeCode>` each value name is the
/// packed ProductCode of one installed product of that line. Checked
/// read-only against `MsiEnumRelatedProducts` (the `WindowsInstaller.Installer`
/// `RelatedProducts` COM call) on Windows 11: both list the same ProductCodes.
///
/// - per-machine: `HKLM\SOFTWARE\Classes\Installer\UpgradeCodes`
/// - per-user: `HKCU\Software\Microsoft\Installer\UpgradeCodes`, and
///   `HKU\<SID>\Software\Microsoft\Installer\UpgradeCodes` for other users
///
/// A key that cannot be read leaves the index without its products; the
/// identity then falls back to the name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MsiUpgradeIndex {
    /// Packed ProductCode (uppercase) -> braced UpgradeCode (uppercase).
    by_product: HashMap<String, String>,
}

const MACHINE_UPGRADE_CODES: &str = r"SOFTWARE\Classes\Installer\UpgradeCodes";
const USER_UPGRADE_CODES: &str = r"Software\Microsoft\Installer\UpgradeCodes";

impl MsiUpgradeIndex {
    /// Reads every index location this process can see.
    pub fn read(other_user_sids: &[String]) -> Self {
        let mut index = Self::default();
        index.read_key(windows_registry::LOCAL_MACHINE, MACHINE_UPGRADE_CODES);
        index.read_key(windows_registry::CURRENT_USER, USER_UPGRADE_CODES);
        for sid in other_user_sids {
            index.read_key(
                windows_registry::USERS,
                &format!(r"{sid}\{USER_UPGRADE_CODES}"),
            );
        }
        index
    }

    fn read_key(&mut self, hive: &windows_registry::Key, path: &str) {
        let Ok(root) = hive.open(path) else {
            return;
        };
        let Ok(codes) = root.keys() else {
            return;
        };
        for packed_upgrade in codes {
            let Ok(key) = root.open(&packed_upgrade) else {
                continue;
            };
            let Ok(products) = key.values() else {
                continue;
            };
            let names: Vec<String> = products.map(|(name, _)| name).collect();
            self.insert(&packed_upgrade, names.iter().map(String::as_str));
        }
    }

    /// Records the packed ProductCodes registered under one packed
    /// UpgradeCode. Malformed names are skipped.
    pub fn insert<'a>(
        &mut self,
        packed_upgrade: &str,
        packed_products: impl IntoIterator<Item = &'a str>,
    ) {
        let Some(upgrade_code) = unpack_guid(packed_upgrade) else {
            return;
        };
        for product in packed_products {
            if unpack_guid(product).is_some() {
                self.by_product
                    .insert(product.trim().to_ascii_uppercase(), upgrade_code.clone());
            }
        }
    }

    /// The braced UpgradeCode of a braced ProductCode.
    pub fn upgrade_code(&self, product_code: &str) -> Option<String> {
        self.by_product.get(&pack_guid(product_code)?).cloned()
    }

    /// Sets `raw.upgrade_code` for MSI entries keyed by their ProductCode.
    fn fill(&self, raw: &mut RawUninstallEntry) {
        if raw.windows_installer == Some(1) && is_product_code(&raw.key_name) {
            raw.upgrade_code = self.upgrade_code(&raw.key_name);
        }
    }
}

/// Windows Installer's packed GUID form: the first three groups reversed
/// character by character, then each byte of the last two groups with its
/// two hex digits swapped. `{572C25BD-AB18-B702-9ED7-6F0CC6821847}` packs
/// to `DB52C27581BA207BE97DF6C06C288174`. Uppercase, no braces.
pub fn pack_guid(guid: &str) -> Option<String> {
    if !is_product_code(guid) {
        return None;
    }
    let hex: Vec<char> = guid
        .trim()
        .chars()
        .filter(char::is_ascii_hexdigit)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    Some(swap_packed(&hex))
}

/// Inverse of [`pack_guid`]: braced, uppercase GUID.
pub fn unpack_guid(packed: &str) -> Option<String> {
    let packed = packed.trim();
    if packed.len() != 32 || !packed.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let hex: Vec<char> = packed.chars().map(|c| c.to_ascii_uppercase()).collect();
    let plain = swap_packed(&hex);
    Some(format!(
        "{{{}-{}-{}-{}-{}}}",
        &plain[0..8],
        &plain[8..12],
        &plain[12..16],
        &plain[16..20],
        &plain[20..32]
    ))
}

/// The packing permutation; it is its own inverse.
fn swap_packed(hex: &[char]) -> String {
    let mut out = String::with_capacity(32);
    out.extend(hex[0..8].iter().rev());
    out.extend(hex[8..12].iter().rev());
    out.extend(hex[12..16].iter().rev());
    for pair in hex[16..32].chunks(2) {
        out.push(pair[1]);
        out.push(pair[0]);
    }
    out
}

/// Parses a registry `InstallDate` value (`YYYYMMDD`) as midnight UTC of
/// that day, in Unix milliseconds. Malformed values yield `None` rather than
/// a fabricated timestamp.
fn parse_yyyymmdd_to_unix_ms(value: &str) -> Option<i64> {
    let value = value.trim();
    if value.len() != 8 || !value.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let year: i32 = value[0..4].parse().ok()?;
    let month: u8 = value[4..6].parse().ok()?;
    let day: u8 = value[6..8].parse().ok()?;
    let month = time::Month::try_from(month).ok()?;
    let date = time::Date::from_calendar_date(year, month, day).ok()?;
    Some(date.midnight().assume_utc().unix_timestamp() * 1000)
}

/// One logical registry-backed [`PackageSource`]: reads every configured
/// root and merges them into a single `WindowsRegistry` inventory, and
/// re-arms a [`RegistryWatcher`] per root so any root's change wakes the
/// combined [`Notify`].
pub struct RegistrySource {
    roots: Vec<RegistryRoot>,
    privileged: bool,
    signal: Arc<Notify>,
    watchers: std::sync::Mutex<Vec<RegistryWatcher>>,
    /// Why the last inventory failed, until one succeeds; reported by
    /// [`PackageSource::detect`].
    last_failure: Mutex<Option<String>>,
}

impl RegistrySource {
    /// `privileged` gates reading other logged-on users' `HKU` hives (agent
    /// only - not required for HKLM/HKCU, which work fully unprivileged).
    pub fn new(privileged: bool) -> Self {
        Self {
            roots: vec![
                RegistryRoot::LocalMachine,
                RegistryRoot::LocalMachineWow6432,
                RegistryRoot::CurrentUser,
            ],
            privileged,
            signal: Arc::new(Notify::new()),
            watchers: std::sync::Mutex::new(Vec::new()),
            last_failure: Mutex::new(None),
        }
    }

    /// Enumerates the SIDs of other logged-on users' loaded hives under
    /// `HKEY_USERS` (agent-only; requires read access most processes other
    /// than SYSTEM/admin do not have).
    fn discover_other_user_roots() -> Vec<RegistryRoot> {
        let Ok(keys) = windows_registry::USERS.keys() else {
            return Vec::new();
        };
        keys.filter(|name| is_user_sid(name))
            .map(RegistryRoot::OtherUser)
            .collect()
    }

    fn read_root(root: &RegistryRoot) -> Result<Vec<RawUninstallEntry>, SourceError> {
        let (hive, path) = hive_and_path(root);
        let key = match hive.open(&path) {
            Ok(key) => key,
            // Missing key (no WOW6432Node on 32-bit Windows, a user hive
            // without any installs) is not an error - just an empty root.
            Err(_) => return Ok(Vec::new()),
        };
        let names: Vec<String> = match key.keys() {
            Ok(iter) => iter.collect(),
            Err(err) => return Err(SourceError::Io(err.to_string())),
        };
        let mut entries = Vec::with_capacity(names.len());
        for key_name in names {
            let Ok(sub) = key.open(&key_name) else {
                continue; // permission denied on one entry - skip, keep going
            };
            entries.push(RawUninstallEntry {
                key_name: key_name.clone(),
                display_name: sub.get_string("DisplayName").ok(),
                display_version: sub.get_string("DisplayVersion").ok(),
                publisher: sub.get_string("Publisher").ok(),
                install_date: sub.get_string("InstallDate").ok(),
                install_location: sub.get_string("InstallLocation").ok(),
                uninstall_string: sub.get_string("UninstallString").ok(),
                windows_installer: sub.get_u32("WindowsInstaller").ok(),
                system_component: sub.get_u32("SystemComponent").ok(),
                parent_key_name: sub.get_string("ParentKeyName").ok(),
                estimated_size: sub.get_u32("EstimatedSize").ok(),
                upgrade_code: None,
            });
        }
        Ok(entries)
    }
}

/// Resolves the predefined hive and subkey path for one [`RegistryRoot`].
/// Shared by [`RegistrySource`] (enumeration) and
/// [`super::watcher::RegistryWatcher`] (change notification), so both open
/// the exact same key.
pub(super) fn hive_and_path(root: &RegistryRoot) -> (&'static windows_registry::Key, String) {
    match root {
        RegistryRoot::LocalMachine => (windows_registry::LOCAL_MACHINE, UNINSTALL_SUBPATH.into()),
        RegistryRoot::LocalMachineWow6432 => (
            windows_registry::LOCAL_MACHINE,
            WOW6432_UNINSTALL_SUBPATH.into(),
        ),
        RegistryRoot::CurrentUser => (windows_registry::CURRENT_USER, UNINSTALL_SUBPATH.into()),
        RegistryRoot::OtherUser(sid) => (
            windows_registry::USERS,
            format!(r"{sid}\{UNINSTALL_SUBPATH}"),
        ),
    }
}

fn is_user_sid(name: &str) -> bool {
    // Loaded per-user hives are keyed by SID (`S-1-5-21-...`); `HKEY_USERS`
    // also contains `<sid>_Classes` shadow keys, which we skip (they mirror
    // the same user's `HKCU\Software\Classes`, not a separate account).
    name.starts_with("S-1-5-21-") && !name.ends_with("_Classes")
}

#[async_trait]
impl PackageSource for RegistrySource {
    fn kind(&self) -> PackageSourceKind {
        PackageSourceKind::WindowsRegistry
    }

    fn detect(&self) -> SourceStatus {
        let mut live_changes = true;
        let last_failure = self
            .last_failure
            .lock()
            .expect("failure lock poisoned")
            .clone();
        let availability = match Self::read_root(&RegistryRoot::LocalMachine) {
            Ok(_) => match last_failure {
                None => SourceAvailability::Available,
                Some(reason) => SourceAvailability::Degraded { reason },
            },
            Err(err) => {
                live_changes = false;
                SourceAvailability::Degraded {
                    reason: err.to_string(),
                }
            }
        };
        SourceStatus {
            source: self.kind(),
            availability,
            live_changes,
        }
    }

    fn strategy(&self) -> ChangeStrategy {
        ChangeStrategy::Snapshot
    }

    async fn inventory(&self) -> Result<Vec<PackageRecord>, SourceError> {
        let other_users = if self.privileged {
            Self::discover_other_user_roots()
        } else {
            Vec::new()
        };
        {
            let mut watchers = self.watchers.lock().expect("watcher lock poisoned");
            watchers.clear();
        }
        let signal = self.signal.clone();
        let other_user_sids: Vec<String> = other_users
            .iter()
            .filter_map(|root| match root {
                RegistryRoot::OtherUser(sid) => Some(sid.clone()),
                _ => None,
            })
            .collect();
        let roots = {
            let mut roots = self.roots.clone();
            roots.extend(other_users);
            roots
        };

        let (records, watchers, failures) = tokio::task::spawn_blocking(move || {
            let upgrade_codes = MsiUpgradeIndex::read(&other_user_sids);
            let mut records = Vec::new();
            let mut new_watchers = Vec::new();
            let mut failures = Vec::new();
            for root in &roots {
                match RegistrySource::read_root(root) {
                    Ok(mut entries) => {
                        for raw in &mut entries {
                            upgrade_codes.fill(raw);
                        }
                        records.extend(entries.iter().filter_map(|raw| parse_entry(root, raw)));
                        if let Ok(watcher) = RegistryWatcher::arm(root, signal.clone()) {
                            new_watchers.push(watcher);
                        }
                    }
                    Err(err) => failures.push(format!("{}: {err}", root.label())),
                }
            }
            (records, new_watchers, failures)
        })
        .await
        .map_err(|err| SourceError::Io(err.to_string()))?;
        *self.watchers.lock().expect("watcher lock poisoned") = watchers;

        // A root that could not be listed would read as every app in it
        // being uninstalled; failing the whole read keeps the previous
        // snapshot for this cycle instead.
        let failure = (!failures.is_empty())
            .then(|| format!("could not read uninstall entries ({})", failures.join("; ")));
        let repeated = std::mem::replace(
            &mut *self.last_failure.lock().expect("failure lock poisoned"),
            failure.clone(),
        ) == failure;
        match failure {
            Some(reason) => {
                if !repeated {
                    tracing::warn!(%reason, "registry inventory incomplete; keeping the previous snapshot");
                }
                Err(SourceError::Io(reason))
            }
            None => Ok(records),
        }
    }

    fn change_signal(&self) -> Option<Arc<Notify>> {
        Some(self.signal.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(key: &str, name: &str, version: &str) -> RawUninstallEntry {
        RawUninstallEntry {
            key_name: key.into(),
            display_name: Some(name.into()),
            display_version: Some(version.into()),
            ..Default::default()
        }
    }

    #[test]
    fn parses_a_plain_exe_installer_entry() {
        let entry = raw("MyApp_is1", "My App", "1.2.3");
        let record = parse_entry(&RegistryRoot::LocalMachine, &entry).unwrap();
        assert_eq!(record.name, "My App");
        assert_eq!(record.version.as_deref(), Some("1.2.3"));
        assert_eq!(record.scope, InstallScope::System);
        assert!(!record.hidden);
        assert_eq!(record.extra["registry_root"], "hklm");
    }

    #[test]
    fn uses_product_code_key_for_msi_installers() {
        let mut entry = raw("{6C6E6F7A-0000-4C4C-9E9E-1234567890AB}", "MSI App", "2.0");
        entry.windows_installer = Some(1);
        let record = parse_entry(&RegistryRoot::LocalMachine, &entry).unwrap();
        assert_eq!(
            record.key,
            PackageKey::product_code("{6C6E6F7A-0000-4C4C-9E9E-1234567890AB}")
        );
    }

    #[test]
    fn non_guid_key_falls_back_to_name_publisher_even_when_windows_installer_flag_is_set() {
        let mut entry = raw("NotAGuid", "Weird App", "1.0");
        entry.windows_installer = Some(1);
        let record = parse_entry(&RegistryRoot::LocalMachine, &entry).unwrap();
        assert_eq!(record.key, PackageKey::name_publisher("Weird App", None));
    }

    #[test]
    fn hides_system_components_and_update_sub_entries() {
        let mut hidden_component = raw("kb1", "Update for Windows", "1");
        hidden_component.system_component = Some(1);
        assert!(
            parse_entry(&RegistryRoot::LocalMachine, &hidden_component)
                .unwrap()
                .hidden
        );

        let mut sub_entry = raw("kb2", "App Hotfix", "1");
        sub_entry.parent_key_name = Some("App".into());
        assert!(
            parse_entry(&RegistryRoot::LocalMachine, &sub_entry)
                .unwrap()
                .hidden
        );
    }

    #[test]
    fn packed_guids_match_the_windows_installer_index() {
        // Read on a Windows 11 host: this ProductCode is listed under this
        // packed UpgradeCode, and `RelatedProducts` agrees.
        assert_eq!(
            pack_guid("{572C25BD-AB18-B702-9ED7-6F0CC6821847}").as_deref(),
            Some("DB52C27581BA207BE97DF6C06C288174")
        );
        assert_eq!(
            unpack_guid("06BF2D18AB612F12050AD12B9F141C69").as_deref(),
            Some("{81D2FB60-16BA-21F2-50A0-1DB2F941C196}")
        );
        assert_eq!(
            unpack_guid(&pack_guid("{6c6e6f7a-0000-4c4c-9e9e-1234567890ab}").unwrap()).as_deref(),
            Some("{6C6E6F7A-0000-4C4C-9E9E-1234567890AB}")
        );
        assert!(pack_guid("MyApp_is1").is_none());
        assert!(unpack_guid("XYZ").is_none());
    }

    #[test]
    fn upgrade_index_fills_msi_entries_only() {
        let mut index = MsiUpgradeIndex::default();
        index.insert(
            "06BF2D18AB612F12050AD12B9F141C69",
            ["DB52C27581BA207BE97DF6C06C288174", "not-packed"],
        );
        assert_eq!(
            index
                .upgrade_code("{572c25bd-ab18-b702-9ed7-6f0cc6821847}")
                .as_deref(),
            Some("{81D2FB60-16BA-21F2-50A0-1DB2F941C196}")
        );

        let mut msi = raw(
            "{572C25BD-AB18-B702-9ED7-6F0CC6821847}",
            "WinRT Intellisense",
            "10.1",
        );
        msi.windows_installer = Some(1);
        index.fill(&mut msi);
        let record = parse_entry(&RegistryRoot::LocalMachine, &msi).unwrap();
        assert_eq!(
            record.extra["identity"],
            "msiu:81d2fb60-16ba-21f2-50a0-1db2f941c196"
        );

        let mut exe = raw("{572C25BD-AB18-B702-9ED7-6F0CC6821847}", "Exe", "1");
        index.fill(&mut exe);
        assert!(exe.upgrade_code.is_none());
    }

    #[test]
    fn the_live_upgrade_index_reads_without_failing() {
        // Contents vary per host; reading must never panic or error.
        let _ = MsiUpgradeIndex::read(&[]);
    }

    #[test]
    fn blank_or_missing_display_name_is_skipped() {
        assert!(parse_entry(&RegistryRoot::LocalMachine, &RawUninstallEntry::default()).is_none());
        let blank = raw("k", "   ", "1");
        assert!(parse_entry(&RegistryRoot::LocalMachine, &blank).is_none());
    }

    #[test]
    fn hkcu_and_hku_entries_are_user_scoped() {
        let entry = raw("k", "User App", "1");
        assert_eq!(
            parse_entry(&RegistryRoot::CurrentUser, &entry)
                .unwrap()
                .scope,
            InstallScope::User {
                user: "current".into()
            }
        );
        assert_eq!(
            parse_entry(
                &RegistryRoot::OtherUser("S-1-5-21-1-2-3-1001".into()),
                &entry
            )
            .unwrap()
            .scope,
            InstallScope::User {
                user: "S-1-5-21-1-2-3-1001".into()
            }
        );
    }

    #[test]
    fn install_date_parses_yyyymmdd_as_utc_midnight() {
        assert_eq!(
            parse_yyyymmdd_to_unix_ms("20240101"),
            Some(1_704_067_200_000)
        );
        assert_eq!(parse_yyyymmdd_to_unix_ms("not-a-date"), None);
        assert_eq!(parse_yyyymmdd_to_unix_ms("202413"), None);
        assert_eq!(parse_yyyymmdd_to_unix_ms("20241301"), None);
    }

    #[test]
    fn product_code_detection_requires_full_guid_shape() {
        assert!(is_product_code("{6C6E6F7A-0000-4C4C-9E9E-1234567890AB}"));
        assert!(!is_product_code("MyApp_is1"));
        assert!(!is_product_code("{not-a-guid}"));
    }

    #[test]
    fn other_user_sid_filter_excludes_classes_shadow_keys() {
        assert!(is_user_sid("S-1-5-21-1-2-3-1001"));
        assert!(!is_user_sid("S-1-5-21-1-2-3-1001_Classes"));
        assert!(!is_user_sid(".DEFAULT"));
        assert!(!is_user_sid("S-1-5-18"));
    }

    /// Fixture-based scenarios: `tests/fixtures/installs/windows/*.reg` are
    /// realistic `reg export` snapshots, parsed with [`parse_reg_export`] and
    /// [`parse_entry`] exactly as a live read would produce them, then run
    /// through the real `common::InventoryDiff` - no live registry involved,
    /// and these fail if either the registry parsing or the shared diff
    /// logic regresses.
    mod fixtures {
        use super::*;
        use crate::installs::common::InventoryDiff;
        use uplink_proto::installs::{InstallEventKind, TimestampPrecision};

        fn snapshot(reg_text: &str) -> Vec<PackageRecord> {
            parse_reg_export(reg_text)
                .iter()
                .filter_map(|(root, raw)| parse_entry(root, raw))
                .collect()
        }

        fn diff(previous: &str, current: &str) -> Vec<uplink_proto::installs::InstallEvent> {
            diff_records(&snapshot(previous), &snapshot(current))
        }

        fn diff_records(
            previous: &[PackageRecord],
            current: &[PackageRecord],
        ) -> Vec<uplink_proto::installs::InstallEvent> {
            InventoryDiff::new().diff(
                previous,
                current,
                1_700_000_000_000,
                TimestampPrecision::Detected,
                &PackageSourceKind::WindowsRegistry,
            )
        }

        fn by_name(
            events: &[uplink_proto::installs::InstallEvent],
        ) -> Vec<(String, InstallEventKind)> {
            let mut summary: Vec<_> = events
                .iter()
                .map(|e| (e.package.name.clone(), e.kind.clone()))
                .collect();
            summary.sort_by(|a, b| a.0.cmp(&b.0));
            summary
        }

        fn updated(from: &str) -> InstallEventKind {
            InstallEventKind::Updated {
                from_version: Some(from.into()),
            }
        }

        #[test]
        fn versioned_names_and_new_bundle_keys_pair_into_updates() {
            let previous = include_str!(
                "../../../tests/fixtures/installs/windows/upgrade_versioned_name_previous.reg"
            );
            let current = include_str!(
                "../../../tests/fixtures/installs/windows/upgrade_versioned_name_current.reg"
            );
            assert_eq!(
                by_name(&diff(previous, current)),
                vec![
                    ("7-Zip 24.08 (x64)".to_string(), updated("23.01")),
                    (
                        "Microsoft Visual C++ 2015-2022 Redistributable (x64) - 14.40.33810"
                            .to_string(),
                        updated("14.38.33135.0")
                    ),
                    (
                        "Microsoft Visual C++ 2015-2022 Redistributable (x86) - 14.40.33810"
                            .to_string(),
                        updated("14.38.33135.0")
                    ),
                    ("New Tool".to_string(), InstallEventKind::Installed),
                    ("Old Tool".to_string(), InstallEventKind::Uninstalled),
                ]
            );
        }

        #[test]
        fn a_new_product_code_with_the_same_upgrade_code_is_one_update() {
            let previous = include_str!(
                "../../../tests/fixtures/installs/windows/upgrade_new_productcode_previous.reg"
            );
            let current = include_str!(
                "../../../tests/fixtures/installs/windows/upgrade_new_productcode_current.reg"
            );
            let events = diff(previous, current);
            assert_eq!(
                by_name(&events),
                vec![("Contoso Agent 2024".to_string(), updated("23.4.0"))]
            );
            assert_eq!(
                events[0].package.key,
                PackageKey::product_code("{11111111-AAAA-4BBB-8CCC-000000002024}")
            );
        }

        #[test]
        fn a_multi_root_product_reports_one_version_in_any_listing_order() {
            let text = include_str!(
                "../../../tests/fixtures/installs/windows/multi_root_version_flip.reg"
            );
            let listed = snapshot(text);
            let mut reversed = listed.clone();
            reversed.reverse();
            assert!(diff_records(&listed, &reversed).is_empty());
            assert!(diff_records(&reversed, &listed).is_empty());
            let merged = InventoryDiff::merge(reversed);
            assert_eq!(merged.len(), 1);
            assert_eq!(merged[0].version.as_deref(), Some("1.10"));
        }

        #[test]
        fn inventories_stored_before_identities_existed_cause_no_events() {
            let previous = include_str!(
                "../../../tests/fixtures/installs/windows/upgrade_versioned_name_current.reg"
            );
            let mut stored = snapshot(previous);
            for record in &mut stored {
                record.extra.remove("identity");
            }
            assert!(diff_records(&stored, &snapshot(previous)).is_empty());
        }

        #[test]
        fn install_update_uninstall_scenario_produces_exactly_the_expected_events() {
            let previous =
                include_str!("../../../tests/fixtures/installs/windows/uninstall_previous.reg");
            let current =
                include_str!("../../../tests/fixtures/installs/windows/uninstall_current.reg");
            let mut events = diff(previous, current);
            events.sort_by(|a, b| a.package.name.cmp(&b.package.name));

            let summary: Vec<(&str, InstallEventKind)> = events
                .iter()
                .map(|e| (e.package.name.as_str(), e.kind.clone()))
                .collect();
            assert_eq!(
                summary,
                vec![
                    ("New App", InstallEventKind::Installed),
                    (
                        "Old Version App",
                        InstallEventKind::Updated {
                            from_version: Some("1.0.0".into())
                        }
                    ),
                    ("Removed App", InstallEventKind::Uninstalled),
                ]
            );
            // "Kept App" is unchanged, so it must not appear at all.
            assert!(events.iter().all(|e| e.package.name != "Kept App"));
        }

        #[test]
        fn estimated_size_is_reported_in_bytes_and_absent_when_missing() {
            let current =
                include_str!("../../../tests/fixtures/installs/windows/uninstall_current.reg");
            let sizes: Vec<(String, Option<u64>)> = snapshot(current)
                .into_iter()
                .map(|record| (record.name, record.size_bytes))
                .collect();
            assert_eq!(
                sizes,
                vec![
                    ("Kept App".to_string(), None),
                    ("Old Version App".to_string(), None),
                    ("New App".to_string(), Some(4_096 * 1024)),
                ]
            );
        }

        #[test]
        fn hidden_entries_never_produce_events_even_on_first_appearance() {
            let hidden =
                include_str!("../../../tests/fixtures/installs/windows/hidden_entries.reg");
            assert!(diff("", hidden).is_empty());
        }

        #[test]
        fn chocolatey_attribution_merges_into_the_registry_record_without_a_duplicate() {
            let registry_reg = include_str!(
                "../../../tests/fixtures/installs/windows/registry_for_attribution.reg"
            );
            let chocolatey_lib =
                include_str!("../../../tests/fixtures/installs/windows/chocolatey_lib.txt");
            let chocolatey_names: Vec<String> =
                chocolatey_lib.lines().map(str::to_string).collect();

            let mut records = snapshot(registry_reg);
            crate::installs::windows::attribution::apply_labels(
                &mut records,
                &[],
                &chocolatey_names,
                &[],
            );

            // One logical record (registry primary + Chocolatey attribution),
            // not two - the whole point of source attribution.
            assert_eq!(records.len(), 1);
            assert_eq!(records[0].source, PackageSourceKind::WindowsRegistry);
            assert_eq!(records[0].attributions, vec![PackageSourceKind::Chocolatey]);
        }
    }
}
