/**
 * Canonical repository location and the end-user links built from it for the
 * About screen: licence text, third-party notices, source code and
 * documentation. GitLab's file-view URL form is `/-/blob/main/PATH`.
 */
export const REPOSITORY_URL = "https://gitlab.wobig.tech/applications/arcane-uplink";

function repositoryFileUrl(path: string): string {
  return `${REPOSITORY_URL}/-/blob/main/${path}`;
}

export const SOURCE_CODE_URL = REPOSITORY_URL;
export const LICENSE_URL = repositoryFileUrl("LICENSE");
export const THIRD_PARTY_NOTICES_URL = repositoryFileUrl("ui/THIRD_PARTY_NOTICES");
export const DOCUMENTATION_URL = repositoryFileUrl("README.md");
