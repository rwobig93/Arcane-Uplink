//! Canonical repository location and the end-user links built from it. GitLab's file-view URL
//! form is `/-/blob/main/PATH`.

pub const REPOSITORY_URL: &str = "https://gitlab.wobig.tech/applications/arcane-uplink";

pub const SOURCE_CODE_URL: &str = REPOSITORY_URL;

/// A file of the repository on its main branch.
pub fn repository_file_url(path: &str) -> String {
    format!("{REPOSITORY_URL}/-/blob/main/{path}")
}

pub fn license_url() -> String {
    repository_file_url("LICENSE")
}

pub fn third_party_notices_url() -> String {
    repository_file_url("THIRD_PARTY_NOTICES")
}

pub fn documentation_url() -> String {
    repository_file_url("docs/user/README.md")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_links_point_at_the_main_branch() {
        assert_eq!(
            license_url(),
            "https://gitlab.wobig.tech/applications/arcane-uplink/-/blob/main/LICENSE"
        );
        assert!(documentation_url().ends_with("/-/blob/main/docs/user/README.md"));
        assert!(third_party_notices_url().ends_with("/-/blob/main/THIRD_PARTY_NOTICES"));
    }
}
