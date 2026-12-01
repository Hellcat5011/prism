//! Prism's keyring daemon (org.freedesktop.secrets). See `prism_secret::daemon`.

fn main() {
    std::process::exit(prism_secret::daemon::run());
}
