//! Prepares (never publishes) a signed self-update of Mailstream NSH for NSH's updater
//! (`nsh/updater`, MS-523) from an already signed app bundle: its `tar.gz`, the manifest
//! `latest.json` and its signature `latest.json.sig`, written with the very `nsh-updater` the app
//! checks them with. `scripts/ci-publish.sh` runs it in CI; `scripts/publish-nsh-update.py`
//! uploads what it writes.
//!
//! Usage: mailstream-nsh-release prepare APP OUT --key-file FILE [--notes FILE]
//!
//! APP must carry its update configuration (`scripts/nsh-bundle.sh` with `NSH_UPDATES=1`): the
//! id, version and feed come from it, and the signed manifest is checked against its public key
//! as an earlier installed version will check it, so a wrong signing key fails here, not in every
//! installed app. FILE holds the Ed25519 signing seed (base64, as `nsh keygen`'s `.secret`); the
//! seed never appears on the command line. Notes are Markdown, shown in the update prompt.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};

use nsh_updater::{Asset, CONFIG_ASSET, Config, MANIFEST, Manifest, SIGNATURE};

const USAGE: &str = "usage: mailstream-nsh-release prepare APP OUT --key-file FILE [--notes FILE]";

fn main() -> ExitCode {
    match run(std::env::args().skip(1)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("mailstream-nsh-release: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let (mut positional, mut key_file, mut notes) = (Vec::new(), None, None);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--key-file" => key_file = Some(PathBuf::from(args.next().ok_or(USAGE)?)),
            "--notes" => notes = Some(PathBuf::from(args.next().ok_or(USAGE)?)),
            _ => positional.push(arg),
        }
    }
    let [command, app, out] = positional.as_slice() else {
        return Err(USAGE.into());
    };
    if command != "prepare" {
        return Err(USAGE.into());
    }
    let key_file = key_file.ok_or(USAGE)?;
    let secret = read_text(&key_file)?;
    let notes = notes.map(|path| read_text(&path)).transpose()?;
    prepare(Path::new(app), Path::new(out), secret.trim(), notes)
}

fn read_text(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn prepare(app: &Path, out: &Path, secret: &str, notes: Option<String>) -> Result<(), String> {
    let config_path = app.join("Contents/Resources/nsh/assets").join(CONFIG_ASSET);
    let config_bytes = fs::read(&config_path).map_err(|e| {
        format!("{}: {e} (bundle it with NSH_UPDATES=1)", config_path.display())
    })?;
    let config = Config::parse(&config_bytes).map_err(|e| e.to_string())?;
    verify_code_signature(app)?;

    let platform = nsh_updater::platform();
    let name = format!("Mailstream-NSH-{}-{platform}.tar.gz", config.version);
    fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let out = out.canonicalize().map_err(|e| format!("{}: {e}", out.display()))?;
    let archive = out.join(&name);
    pack(app, &archive)?;
    let bytes = fs::read(&archive).map_err(|e| format!("{}: {e}", archive.display()))?;

    let (manifest, signature) = signed_manifest(&config, &platform, &name, &bytes, secret, notes)?;
    fs::write(out.join(MANIFEST), manifest).map_err(|e| e.to_string())?;
    fs::write(out.join(SIGNATURE), signature).map_err(|e| e.to_string())?;
    println!("Prepared {} {name}, {MANIFEST} and {SIGNATURE} in {}", config.version, out.display());
    Ok(())
}

/// `latest.json` offering `archive` (named `name`, beside the manifest) to `platform`, and its
/// signature, checked as an earlier version of the app checks them: against the app's own
/// public key, feed and platform.
fn signed_manifest(
    config: &Config,
    platform: &str,
    name: &str,
    archive: &[u8],
    secret: &str,
    notes: Option<String>,
) -> Result<(Vec<u8>, String), String> {
    let feed = match (&config.url, &config.public_key) {
        (Some(feed), Some(_)) => feed,
        _ => return Err("the app's update configuration must name its feed (url) and publicKey".into()),
    };
    let sha256 = nsh_updater::sha256(archive);
    let mut asset = Asset::default();
    asset.url = name.to_owned();
    asset.sha256 = Some(sha256.clone());
    asset.size = Some(archive.len() as u64);
    let mut manifest = Manifest::default();
    manifest.id = config.id.clone();
    manifest.version = config.version.clone();
    manifest.notes = notes.filter(|notes| !notes.trim().is_empty());
    manifest.platforms.insert(platform.to_owned(), asset);
    let json = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;
    let signature = nsh_updater::sign(secret, &json).map_err(|e| e.to_string())?;

    let mut earlier = config.clone();
    earlier.version = "0.0.0".into();
    let offered = earlier
        .check(&json, Some(signature.as_bytes()), platform)
        .map_err(|e| format!("the app would refuse this update: {e}"))?
        .ok_or("the manifest offers an earlier version nothing")?;
    let expected = format!("{}{name}", &feed[..=feed.rfind('/').unwrap_or(0)]);
    if offered.url != expected || offered.sha256.as_deref() != Some(&sha256) {
        return Err(format!("the manifest offers {} instead of {expected}", offered.url));
    }
    Ok((json, signature))
}

/// The installed app accepts only a bundle `codesign` accepts; refuse to publish another.
#[cfg(target_os = "macos")]
fn verify_code_signature(app: &Path) -> Result<(), String> {
    let status = Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(app)
        .status()
        .map_err(|e| format!("codesign: {e}"))?;
    status
        .success()
        .then_some(())
        .ok_or_else(|| format!("{}: its code signature is not valid", app.display()))
}

#[cfg(not(target_os = "macos"))]
fn verify_code_signature(_: &Path) -> Result<(), String> {
    Ok(())
}

/// The bundle as the archive's one entry, without extended attributes or AppleDouble files.
fn pack(app: &Path, archive: &Path) -> Result<(), String> {
    let (Some(parent), Some(name)) = (app.parent(), app.file_name()) else {
        return Err(format!("{}: not an app bundle", app.display()));
    };
    let parent = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
    let mut tar = Command::new("tar");
    tar.env("COPYFILE_DISABLE", "1").arg("--no-xattrs");
    #[cfg(target_os = "macos")]
    tar.arg("--no-mac-metadata");
    let status = tar
        .arg("-czf")
        .arg(archive)
        .arg("-C")
        .arg(parent)
        .arg(name)
        .status()
        .map_err(|e| format!("tar: {e}"))?;
    status.success().then_some(()).ok_or_else(|| "tar failed".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    // RFC 8032's first Ed25519 test vector, base64.
    const SECRET: &str = "nWGxne/9WmC6hEr0kuwsxERJxWl7MmkZcDusAxyuf2A=";
    const PUBLIC: &str = "11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo=";
    const FEED: &str = "https://github.com/taooceros/mailstream/releases/download/updates/latest.json";

    fn config(public: &str) -> Config {
        Config::parse(
            format!(r#"{{"id":"dev.mailstream.Mailstream","version":"0.1.7","url":"{FEED}","publicKey":"{public}"}}"#)
                .as_bytes(),
        )
        .unwrap()
    }

    #[test]
    fn the_manifest_offers_the_archive_beside_it_to_earlier_versions() {
        let name = "Mailstream-NSH-0.1.7-macos-aarch64.tar.gz";
        let (json, signature) =
            signed_manifest(&config(PUBLIC), "macos-aarch64", name, b"archive", SECRET, Some("notes".into()))
                .unwrap();
        nsh_updater::verify(PUBLIC, &json, signature.as_bytes()).unwrap();
        let manifest: Manifest = serde_json::from_slice(&json).unwrap();
        assert_eq!(manifest.version, "0.1.7");
        assert_eq!(manifest.notes.as_deref(), Some("notes"));
        let asset = &manifest.platforms["macos-aarch64"];
        assert_eq!(asset.url, name);
        assert_eq!(asset.size, Some(7));
        assert_eq!(asset.sha256.as_deref(), Some(nsh_updater::sha256(b"archive").as_str()));
        // The running version itself is not offered it again.
        assert!(config(PUBLIC).check(&json, Some(signature.as_bytes()), "macos-aarch64").unwrap().is_none());
    }

    #[test]
    fn a_seed_the_app_does_not_trust_is_refused() {
        let other = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
        let err = signed_manifest(&config(PUBLIC), "macos-aarch64", "a.tar.gz", b"x", other, None).unwrap_err();
        assert!(err.contains("refuse"), "{err}");
    }

    #[test]
    fn an_app_without_its_own_feed_and_key_is_refused() {
        let github = Config::parse(br#"{"id":"dev.mailstream.Mailstream","version":"0.1.7","github":"a/b"}"#).unwrap();
        assert!(signed_manifest(&github, "macos-aarch64", "a.tar.gz", b"x", SECRET, None).is_err());
    }
}
