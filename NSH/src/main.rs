//! Native desktop runner for `mailstream-nsh` (`cargo run -p mailstream-nsh`).
//!
//! Flags:
//! - `--seed` (requires `--features seed`): launch over isolated synthetic mail/chat/calendar data
//! - `--light` / `--dark` / `-AppleInterfaceStyle Dark`: force initial appearance
//! - `--fps`: enable NSH's built-in 120Hz performance HUD
//! - `--background`: open the window without activating or stealing keyboard focus (macOS)

#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

#[cfg(target_os = "linux")]
use nsh_platform_linux as platform;
#[cfg(target_os = "macos")]
use nsh_platform_macos as platform;
#[cfg(target_os = "windows")]
use nsh_platform_windows as platform;

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn main() -> impl std::process::Termination {
    env_logger::init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let want_seed = args.iter().any(|a| a == "--seed");
    let want_fps = args.iter().any(|a| a == "--fps");
    let want_background = args.iter().any(|a| a == "--background");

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

    let mut options = platform::AppOptions {
        title: "Mailstream".to_owned(),
        #[cfg(target_os = "macos")]
        app_id: "dev.mailstream.MailstreamNSH".to_owned(),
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
        mailstream_nsh::swipe::install_macos_trackpad_monitor();
    }

    let result = platform::run_app(
        platform::AppSource::Rust(platform::Root::of::<mailstream_nsh::App>()),
        options,
    );

    #[cfg(feature = "seed")]
    if let Some(dir) = _seed_dir {
        let _ = std::fs::remove_dir_all(dir);
    }

    result
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
compile_error!(
    "Run this binary on macOS, Windows or Linux; use `nsh run` for iOS, Android and the web."
);
