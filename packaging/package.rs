use std::{
    env,
    error::Error,
    fs, io,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::Command,
};

const APP: &str = "Harness².app";
const DMG: &str = "Harness2-1.0.0-universal.dmg";

fn run(command: &mut Command) -> io::Result<()> {
    if command.status()?.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("Command failed: {command:?}")))
    }
}

fn copy_resource(from: &Path, to: &Path) -> io::Result<()> {
    fs::copy(from, to)?;
    fs::set_permissions(to, fs::Permissions::from_mode(0o644))
}

struct Stage(PathBuf);

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let root = env::current_dir()?;
    let packaging = root.join("packaging");
    let dist = root.join("dist");
    fs::create_dir_all(&dist)?;
    let staged = dist.join(format!(".package-{}", std::process::id()));
    fs::create_dir(&staged)?;
    let stage = Stage(staged);

    let payload = stage.0.join("payload");
    let app = payload.join(APP);
    let contents = app.join("Contents");
    let macos = contents.join("MacOS");
    let resources = contents.join("Resources");
    for path in [&payload, &app, &contents, &macos, &resources] {
        fs::create_dir(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    }
    copy_resource(&packaging.join("Info.plist"), &contents.join("Info.plist"))?;
    copy_resource(
        &packaging.join("Harness.icns"),
        &resources.join("Harness.icns"),
    )?;
    for notice in ["LICENSE", "NOTICE", "THIRD_PARTY_NOTICES.txt"] {
        copy_resource(&root.join(notice), &resources.join(notice))?;
    }
    run(Command::new("/usr/bin/plutil")
        .arg("-lint")
        .arg(contents.join("Info.plist")))?;

    let executable = macos.join("Harness");
    let target = root.join("target");
    run(Command::new("/usr/bin/lipo")
        .arg("-create")
        .arg(target.join("aarch64-apple-darwin/release/harness2-desktop"))
        .arg(target.join("x86_64-apple-darwin/release/harness2-desktop"))
        .arg("-output")
        .arg(&executable))?;
    let architectures = Command::new("/usr/bin/lipo")
        .arg("-archs")
        .arg(&executable)
        .output()?;
    let architectures_text = std::str::from_utf8(&architectures.stdout)?;
    let mut architectures_list: Vec<_> = architectures_text.split_ascii_whitespace().collect();
    architectures_list.sort_unstable();
    if !architectures.status.success() || architectures_list != ["arm64", "x86_64"] {
        return Err(io::Error::other("Expected arm64 and x86_64 executable slices").into());
    }
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755))?;
    run(Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", "-"])
        .arg(&app))?;
    run(Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(&app))?;

    symlink("/Applications", payload.join("Applications"))?;
    let image = stage.0.join(DMG);
    run(Command::new("/usr/bin/hdiutil")
        .args([
            "create",
            "-volname",
            "Harness²",
            "-format",
            "UDZO",
            "-srcfolder",
        ])
        .arg(&payload)
        .arg(&image))?;
    run(Command::new("/usr/bin/hdiutil").arg("verify").arg(&image))?;
    let hash = Command::new("/usr/bin/shasum")
        .args(["-a", "256", DMG])
        .current_dir(&stage.0)
        .output()?;
    if !hash.status.success() {
        return Err(io::Error::other("Could not calculate the DMG checksum").into());
    }
    let checksum = format!("{DMG}.sha256");
    fs::write(stage.0.join(&checksum), hash.stdout)?;

    // Keep the previous app available until the new DMG and signature are verified.
    let release_app = dist.join(APP);
    let backup = stage.0.join("previous.app");
    if release_app.symlink_metadata().is_ok() {
        fs::rename(&release_app, &backup)?;
    }
    if let Err(error) = fs::rename(&app, &release_app) {
        if backup.symlink_metadata().is_ok() {
            if let Err(restore_error) = fs::rename(&backup, &release_app) {
                eprintln!(
                    "Could not restore previous app. Kept {}: {restore_error}",
                    backup.display()
                );
                std::mem::forget(stage);
            }
        }
        return Err(error.into());
    }
    fs::rename(image, dist.join(DMG))?;
    fs::rename(stage.0.join(&checksum), dist.join(checksum))?;
    println!("Launch with open \"{}\"", release_app.display());
    println!("Disk image: {}", dist.join(DMG).display());
    Ok(())
}
