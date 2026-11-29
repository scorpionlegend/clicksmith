use std::{
    ffi::CString,
    fs::{self, File},
    io::Write,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use crate::{
    UpdateInstallResult, configured_updater, release_asset_identifier, verify_sha256_digest,
};

const BUNDLE_ID: &str = "com.scorpionlegend.clicksmith";

pub(crate) fn release_asset(
    release: &self_update::Release,
) -> Result<&self_update::ReleaseAsset, String> {
    let name = format!("clicksmith-{}.dmg", release_asset_identifier());
    release
        .assets()
        .iter()
        .find(|asset| asset.name() == name)
        .ok_or_else(|| format!("Release does not contain {name}"))
}

fn run(command: &mut Command, description: &str) -> Result<(), String> {
    let output = command
        .output()
        .map_err(|error| format!("{description}: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "{description}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

fn plist_value(plist: &Path, key: &str) -> Result<String, String> {
    let output = Command::new("/usr/bin/plutil")
        .args(["-extract", key, "raw", "-o", "-", "--"])
        .arg(plist)
        .output()
        .map_err(|error| format!("Could not read app metadata: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "Could not read {key} from app metadata: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    String::from_utf8(output.stdout)
        .map(|value| value.trim().to_owned())
        .map_err(|error| format!("Invalid app metadata: {error}"))
}

fn validate_bundle(bundle: &Path, version: Option<&str>) -> Result<(), String> {
    let plist = bundle.join("Contents/Info.plist");
    if plist_value(&plist, "CFBundleIdentifier")? != BUNDLE_ID {
        return Err("The app bundle has an unexpected identifier.".to_owned());
    }
    if plist_value(&plist, "CFBundleExecutable")? != "clicksmith"
        || !bundle.join("Contents/MacOS/clicksmith").is_file()
    {
        return Err("The app bundle does not contain the expected executable.".to_owned());
    }
    if let Some(version) = version {
        let actual = plist_value(&plist, "CFBundleShortVersionString")?;
        if actual != version {
            return Err(format!(
                "The downloaded app version is {actual}, not {version}."
            ));
        }
    }
    Ok(())
}

fn app_bundle(executable: &Path) -> Result<PathBuf, String> {
    let macos = executable.parent();
    let contents = macos.and_then(Path::parent);
    let bundle = contents.and_then(Path::parent);
    if executable
        .file_name()
        .is_none_or(|name| name != "clicksmith")
        || macos
            .and_then(Path::file_name)
            .is_none_or(|name| name != "MacOS")
        || contents
            .and_then(Path::file_name)
            .is_none_or(|name| name != "Contents")
        || bundle
            .and_then(Path::extension)
            .is_none_or(|ext| ext != "app")
    {
        return Err(
            "Clicksmith must be running from an installed app bundle to update.".to_owned(),
        );
    }
    let bundle = bundle.expect("bundle was checked above");
    validate_bundle(bundle, None)?;
    Ok(bundle.to_path_buf())
}

fn stage_image(image: &Path, work: &Path, version: &str) -> Result<PathBuf, (String, bool)> {
    let mount = work.join("mount");
    fs::create_dir(&mount)
        .map_err(|error| (format!("Could not create mount point: {error}"), false))?;
    let mut child = Command::new("/usr/bin/hdiutil")
        .args(["attach", "-readonly", "-nobrowse", "-mountpoint"])
        .arg(&mount)
        .arg(image)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| (format!("Could not start disk image mount: {error}"), false))?;
    // Clicksmith's release images include its MIT license as a mount-time prompt.
    let input = child.stdin.take().expect("piped stdin").write_all(b"Y\n");
    let output = child.wait_with_output().map_err(|error| {
        (
            format!("Could not wait for disk image mount: {error}"),
            true,
        )
    })?;
    if !output.status.success() {
        return Err((
            format!(
                "Could not mount the downloaded disk image: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
            true,
        ));
    }
    if let Err(error) = input {
        let detach = run(
            Command::new("/usr/bin/hdiutil").arg("detach").arg(&mount),
            "Could not unmount the downloaded disk image",
        );
        return match detach {
            Ok(()) => Err((
                format!("Could not provide disk image input: {error}"),
                false,
            )),
            Err(detach_error) => Err((
                format!("Could not provide disk image input: {error}. {detach_error}"),
                true,
            )),
        };
    }

    let staged = work.join("Clicksmith.app");
    let result = (|| {
        let source = mount.join("Clicksmith.app");
        validate_bundle(&source, Some(version))?;
        run(
            Command::new("/usr/bin/ditto").arg(&source).arg(&staged),
            "Could not copy the downloaded app",
        )?;
        validate_bundle(&staged, Some(version))?;
        Ok(staged)
    })();
    let detach = run(
        Command::new("/usr/bin/hdiutil").arg("detach").arg(&mount),
        "Could not unmount the downloaded disk image",
    );
    match (result, detach) {
        (Ok(staged), Ok(())) => Ok(staged),
        (Err(error), Ok(())) => Err((error, false)),
        (Ok(_), Err(error)) => Err((error, true)),
        (Err(error), Err(detach_error)) => Err((format!("{error} {detach_error}"), true)),
    }
}

fn replace_bundle(bundle: &Path, staged: &Path) -> Result<(), String> {
    let bundle = CString::new(bundle.as_os_str().as_bytes())
        .map_err(|_| "The installed app path contains a null byte.")?;
    let staged = CString::new(staged.as_os_str().as_bytes())
        .map_err(|_| "The update path contains a null byte.")?;
    // Both paths are on the same volume; swapping avoids leaving the app missing on failure.
    let result = unsafe { libc::renamex_np(bundle.as_ptr(), staged.as_ptr(), libc::RENAME_SWAP) };
    if result != 0 {
        return Err(format!(
            "Could not replace the app; the previous installation is unchanged: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

pub(crate) fn install(version: &str) -> Result<UpdateInstallResult, String> {
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    install_at(&executable, version)
}

fn install_at(executable: &Path, version: &str) -> Result<UpdateInstallResult, String> {
    let bundle = app_bundle(executable)?;
    let parent = bundle
        .parent()
        .ok_or("The app bundle has no parent directory.")?;
    let work = tempfile::Builder::new()
        .prefix(".clicksmith-update-")
        .tempdir_in(parent)
        .map_err(|error| format!(
            "Cannot update the app in {}: {error}. Move Clicksmith to a writable location, such as Applications.",
            parent.display()
        ))?;
    let release = configured_updater(None)?
        .get_release_version(&format!("v{version}"))
        .map_err(|error| error.to_string())?;
    let asset = release_asset(&release)?;
    let image = work.path().join("update.dmg");
    let mut file = File::create(&image).map_err(|error| error.to_string())?;
    self_update::Download::from_url(asset.download_url())
        .request_header("Accept", "application/octet-stream")
        .timeout(Duration::from_secs(300))
        .max_download_size(128 * 1024 * 1024)
        .download_to(&mut file)
        .map_err(|error| format!("Could not download the update: {error}"))?;
    drop(file);
    verify_sha256_digest(
        &mut File::open(&image).map_err(|error| error.to_string())?,
        asset.digest(),
    )?;
    let staged = match stage_image(&image, work.path(), version) {
        Ok(staged) => staged,
        Err((error, mounted)) => {
            if mounted {
                let path = work.keep();
                return Err(format!(
                    "{error} Update files remain at {}.",
                    path.display()
                ));
            }
            return Err(error);
        }
    };
    replace_bundle(&bundle, &staged)?;
    Ok(UpdateInstallResult::MacBundleUpdated(bundle))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn make_bundle(path: &Path, version: &str) {
        let contents = path.join("Contents");
        fs::create_dir_all(contents.join("MacOS")).unwrap();
        fs::write(contents.join("MacOS/clicksmith"), b"test executable").unwrap();
        fs::write(
            contents.join("Info.plist"),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
                <!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
                <plist version="1.0"><dict>
                <key>CFBundleIdentifier</key><string>{BUNDLE_ID}</string>
                <key>CFBundleExecutable</key><string>clicksmith</string>
                <key>CFBundleShortVersionString</key><string>{version}</string>
                </dict></plist>"#
            ),
        )
        .unwrap();
    }

    #[test]
    fn selects_only_matching_disk_image_and_checks_digest() {
        let name = format!("clicksmith-{}.dmg", release_asset_identifier());
        let mut builder = self_update::Release::builder();
        builder.version("1.2.3").assets([
            self_update::ReleaseAsset::new("other.dmg", "https://example.invalid/other"),
            self_update::ReleaseAsset::new(&name, "https://example.invalid/image"),
        ]);
        let release = builder.build().unwrap();
        assert_eq!(release_asset(&release).unwrap().name(), name);
        #[cfg(feature = "package-managed")]
        assert!(crate::release_supports_current_platform(&release));
        let mut missing = self_update::Release::builder();
        missing
            .version("1.2.3")
            .assets([self_update::ReleaseAsset::new(
                "clicksmith-macos-other.dmg",
                "https://example.invalid/other",
            )]);
        let missing = missing.build().unwrap();
        assert!(release_asset(&missing).is_err());
        #[cfg(feature = "package-managed")]
        assert!(!crate::release_supports_current_platform(&missing));
        assert!(verify_sha256_digest(&mut Cursor::new(b"abc"), None).is_err());
        assert!(
            verify_sha256_digest(
                &mut Cursor::new(b"abc"),
                Some("sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
            )
            .is_ok()
        );
        assert!(
            verify_sha256_digest(
                &mut Cursor::new(b"bad"),
                Some("sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
            )
            .is_err()
        );
    }

    #[test]
    fn stages_disk_image_and_replaces_the_whole_bundle() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        fs::create_dir(&source).unwrap();
        make_bundle(&source.join("Clicksmith.app"), "1.2.3");
        let image = root.path().join("test.dmg");
        run(
            Command::new("/usr/bin/hdiutil")
                .args(["create", "-format", "UDZO", "-srcfolder"])
                .arg(&source)
                .arg(&image),
            "Could not create test image",
        )
        .unwrap();
        let work = tempfile::tempdir_in(root.path()).unwrap();
        let staged = stage_image(&image, work.path(), "1.2.3").unwrap();
        let installed = root.path().join("Installed.app");
        make_bundle(&installed, "1.2.2");
        replace_bundle(&installed, &staged).unwrap();
        validate_bundle(&installed, Some("1.2.3")).unwrap();
        validate_bundle(&staged, Some("1.2.2")).unwrap();
    }

    #[test]
    fn rejects_wrong_bundle_version_and_preserves_failed_replacement() {
        let root = tempfile::tempdir().unwrap();
        let installed = root.path().join("Clicksmith.app");
        make_bundle(&installed, "1.2.2");
        assert!(validate_bundle(&installed, Some("1.2.3")).is_err());
        assert!(replace_bundle(&installed, &root.path().join("missing.app")).is_err());
        validate_bundle(&installed, Some("1.2.2")).unwrap();
    }
}
