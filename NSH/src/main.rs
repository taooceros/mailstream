#![cfg_attr(all(not(debug_assertions), target_os = "windows"), windows_subsystem = "windows")]

//! Native desktop runner for `mailstream-nsh` (`cargo run -p mailstream-nsh`).
//!
//! Flags:
//! - `--seed` (requires `--features seed`): launch over isolated synthetic mail/chat/calendar data
//! - `--shots SCRIPT` (requires `--features seed`, macOS): run scripted background screenshots
//!   (`--out DIR`, `--size WxH`, `--light` / `--dark`, `--keep`)
//! - `--light` / `--dark` / `-AppleInterfaceStyle Dark`: force initial appearance
//! - `--fps`: enable NSH's built-in 120Hz performance HUD
//! - `--background`: open the window without activating or stealing keyboard focus (macOS)

#[cfg(target_os = "linux")]
use nsh_platform_linux as platform;
#[cfg(target_os = "macos")]
use nsh_platform_macos as platform;
#[cfg(target_os = "windows")]
use nsh_platform_windows as platform;

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn main() -> std::process::ExitCode {
    env_logger::init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let bench_mode = mailstream_nsh_core::bench::requested();
    let want_seed = args.iter().any(|a| a == "--seed");
    let want_fps = args.iter().any(|a| a == "--fps") || bench_mode;
    #[cfg(target_os = "macos")]
    let want_background = args.iter().any(|a| a == "--background") || bench_mode;

    let appearance = if args.iter().any(|a| a == "--dark")
        || args
            .windows(2)
            .any(|w| w[0] == "-AppleInterfaceStyle" && w[1].eq_ignore_ascii_case("dark"))
    {
        platform::Appearance::Dark
    } else if args.iter().any(|a| a == "--light") {
        platform::Appearance::Light
    } else {
        platform::Appearance::System
    };

    if let Some(pos) = args.iter().position(|a| a == "--shots") {
        let script = args
            .get(pos + 1)
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                eprintln!("mailstream-nsh: --shots requires a script path");
                std::process::exit(2);
            });
        let out = args
            .iter()
            .position(|a| a == "--out")
            .and_then(|i| args.get(i + 1))
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("mailstream-nsh-shots"));
        let size = args
            .iter()
            .position(|a| a == "--size")
            .and_then(|i| args.get(i + 1))
            .and_then(|s| {
                let (w, h) = s.split_once('x').or_else(|| s.split_once('X'))?;
                Some((w.parse::<i32>().ok()?, h.parse::<i32>().ok()?))
            })
            .unwrap_or((1240, 800));
        let keep = args.iter().any(|a| a == "--keep");
        let dark = matches!(appearance, platform::Appearance::Dark);

        #[cfg(all(target_os = "macos", feature = "seed"))]
        {
            return mailstream_nsh::shots::run(mailstream_nsh::shots::ShotsConfig {
                script,
                out,
                size,
                dark,
                keep,
            });
        }
        #[cfg(not(all(target_os = "macos", feature = "seed")))]
        {
            let _ = (script, out, size, keep, dark);
            eprintln!(
                "mailstream-nsh: --shots requires macOS and `--features seed`; rebuild with `--features seed`"
            );
            return std::process::ExitCode::from(2);
        }
    }

    #[cfg(feature = "seed")]
    let _seed_dir = if want_seed {
        let dir = mailstream_nsh::seed::init_isolated_seed("run");
        log::info!("mailstream-nsh: running over synthetic fixture at {}", dir.display());
        Some(dir)
    } else {
        None
    };

    #[cfg(not(feature = "seed"))]
    if want_seed {
        eprintln!("mailstream-nsh: built without `--features seed`; rebuild with `--features seed`");
        std::process::exit(2);
    }

    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut options = platform::AppOptions {
        title: "Mailstream".to_owned(),
        #[cfg(target_os = "macos")]
        app_id: "dev.mailstream.Mailstream".to_owned(),
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        app_id: "dev.mailstream.nsh".to_owned(),
        size: (1240, 800),
        appearance,
        fps: want_fps,
        ..Default::default()
    };

    #[cfg(target_os = "macos")]
    {
        options.background = want_background;
        options.notifications = true;
        mailstream_nsh::notifications::install_macos_delegate();
        mailstream_nsh::swipe::install_macos_trackpad_monitor();
        force_appkit_appearance(appearance);
        // A published bundle updates itself (MS-523): NSH reads its update configuration as the
        // asset `nsh-updater.json`, keeps downloads and the prompt's choices in `updates/` of the
        // data folder (else `Application Support/default`, the Rust root having no app id), and
        // asks in `nsh/base`'s update window (its `text_view` part), else in a plain alert.
        if let Some(assets) = mailstream_nsh::updates::assets_dir() {
            options.asset_base = Some(nsh_core::image::AssetBase::Directory(assets));
            options.data_dir = Some(mailstream_engine::support_directory().join("NSH"));
            platform::set_ui_sets(vec![nsh_base::registry_of([
                nsh_base::parts::core as nsh_base::parts::Part,
                nsh_base::parts::text_view,
            ])]);
        }
    }

    let result = platform::run_app(
        platform::AppSource::Rust(platform::Root::of::<mailstream_nsh::App>()),
        options,
    );

    #[cfg(feature = "seed")]
    if let Some(dir) = _seed_dir {
        let _ = std::fs::remove_dir_all(dir);
    }

    result.into()
}

/// Gives AppKit the appearance a flag forces, as nsh's views get it: system-drawn parts (the
/// window's Liquid Glass, its frame, menus) otherwise keep the system's.
#[cfg(target_os = "macos")]
fn force_appkit_appearance(appearance: platform::Appearance) {
    use platform::objc2::MainThreadMarker;
    use platform::objc2_app_kit::{
        NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication,
    };

    let name = match appearance {
        // SAFETY: immutable AppKit appearance name constants.
        platform::Appearance::Light => unsafe { NSAppearanceNameAqua },
        platform::Appearance::Dark => unsafe { NSAppearanceNameDarkAqua },
        platform::Appearance::System => return,
    };
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    NSApplication::sharedApplication(mtm)
        .setAppearance(NSAppearance::appearanceNamed(name).as_deref());
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
compile_error!(
    "Run this binary on macOS, Windows or Linux; use `nsh run` for iOS, Android and the web."
);
