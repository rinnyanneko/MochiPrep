//! Update offers and package-manager policy shared by the launcher surfaces.

use std::ffi::OsStr;
use std::time::Duration;

/// The release's update manifest. GitHub's `latest` redirect always points at the newest
/// published release, so this one address never needs to change.
pub const UPDATE_ENDPOINT: &str =
    "https://github.com/rinnyanneko/MochiPrep/releases/latest/download/latest.json";
/// Where an install that cannot replace itself (a system package) sends the owner instead.
pub const RELEASES_PAGE: &str = "https://github.com/rinnyanneko/MochiPrep/releases/latest";

pub const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallKind {
    /// The updater can replace the installed files itself.
    SelfUpdating,
    /// A system package manager owns the files, so the launcher only says a version exists.
    PackageManaged,
}

/// Windows and macOS installs, and a Linux AppImage, update themselves. The AppImage runtime sets
/// `APPIMAGE` to the image's path; any other Linux install (a `.deb`, a distribution package)
/// belongs to the package manager, and writing over its files would break it.
pub fn install_kind(os: &str, appimage: Option<&OsStr>) -> InstallKind {
    let is_appimage = appimage.is_some_and(|path| !path.is_empty());
    if os == "linux" && !is_appimage {
        InstallKind::PackageManaged
    } else {
        InstallKind::SelfUpdating
    }
}

/// A newer release the last check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateOffer {
    pub version: String,
    pub kind: InstallKind,
}

pub fn update_label(offer: &UpdateOffer) -> String {
    match offer.kind {
        InstallKind::SelfUpdating => format!("Update to v{}", offer.version),
        InstallKind::PackageManaged => format!("v{} available", offer.version),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_without_an_appimage_is_package_managed() {
        assert_eq!(install_kind("linux", None), InstallKind::PackageManaged);
        assert_eq!(
            install_kind("linux", Some(OsStr::new(""))),
            InstallKind::PackageManaged
        );
    }

    #[test]
    fn an_appimage_windows_and_macos_update_themselves() {
        assert_eq!(
            install_kind("linux", Some(OsStr::new("/tmp/MochiPrep.AppImage"))),
            InstallKind::SelfUpdating
        );
        assert_eq!(install_kind("windows", None), InstallKind::SelfUpdating);
        assert_eq!(install_kind("macos", None), InstallKind::SelfUpdating);
    }

    #[test]
    fn labels_name_the_version() {
        let offer = |kind| UpdateOffer {
            version: "0.2.0".to_string(),
            kind,
        };
        assert_eq!(
            update_label(&offer(InstallKind::SelfUpdating)),
            "Update to v0.2.0"
        );
        assert_eq!(
            update_label(&offer(InstallKind::PackageManaged)),
            "v0.2.0 available"
        );
    }

    #[test]
    fn the_endpoint_and_release_page_are_the_projects() {
        assert_eq!(
            UPDATE_ENDPOINT,
            "https://github.com/rinnyanneko/MochiPrep/releases/latest/download/latest.json"
        );
        assert_eq!(
            RELEASES_PAGE,
            "https://github.com/rinnyanneko/MochiPrep/releases/latest"
        );
    }
}
