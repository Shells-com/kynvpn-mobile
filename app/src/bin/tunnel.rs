//! The iOS Packet Tunnel extension's executable (`PlugIns/Tunnel.appex`).

fn main() {
    #[cfg(target_os = "ios")]
    kynvpn::ios::provider::main();
    #[cfg(not(target_os = "ios"))]
    eprintln!(
        "Tunnel is the iOS Packet Tunnel extension: package the app with `cargo stipple ios`."
    );
}
