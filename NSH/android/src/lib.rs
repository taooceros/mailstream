//! Android `libnsh.so` entry point for Mailstream NSH.

#[cfg(target_os = "android")]
nsh::main!(nsh::Root::of::<mailstream_nsh::App>());
