# kynvpn-mobile

The Kyn VPN app for Android and iOS: a WireGuard VPN client written in Rust,
with the UI on [Stipple](https://github.com/KarpelesLab/stipple) and
WireGuard from [pktkit](https://github.com/KarpelesLab/pktkit-rs).

It signs in to a Kyn VPN account, lists the locations, and connects to one
(or to the fastest); or it connects with a WireGuard configuration file of
your own.

## Layout

| Path | What |
|---|---|
| `crates/kynvpn-core` | Platform-neutral logic: keys, tunnel configuration (`wg-quick` import), the account API and the signed server list, settings and secrets, routes |
| `crates/kynvpn-tunnel` | The WireGuard engine (pktkit's `wg::Handler` between a TUN device and a UDP socket) and the session that keeps a tunnel up: connect, reconnect, network changes |
| `app` | The Stipple app (`cdylib` for Android, binary for iOS and a desktop preview) and the bridge to each platform's VPN service |
| `app/android` | `KynVpnService` and the Quick Settings tile (Java), their manifest entries and icon, packaged by `cargo stipple` |
| `app/src/ios`, `app/ios` | The iOS Packet Tunnel extension and the entitlements |
| `app/i18n` | The app's strings, in the desktop client's 18 languages (17 offered: see `docs/PLAN.md`) |
| `tools` | `thai-words.swift`: the word list the app breaks Thai lines with |
| `docs/PLAN.md` | Architecture and what is left to do |

## Building and testing

```sh
cargo test                 # everything that runs on the host, no network
cargo run -p kynvpn        # desktop preview of the UI, with a pretend tunnel
cargo clippy --workspace --all-targets
cargo check --workspace --target aarch64-linux-android
cargo check --workspace --target aarch64-apple-ios
```

`cargo test` covers the configuration parser, the API client against a fake
backend, the server list's signature, the engine and the session against a
real WireGuard responder on localhost, and the app itself driven without a
window (`app/tests/ui.rs`; `KYNVPN_SCREENSHOTS=dir` keeps a PNG of each
screen).

Two more tests talk to production with the backend's test token, and are
not run by default:

```sh
cargo test -p kynvpn-core   --test live -- --ignored    # the API, the list, key registration
cargo test -p kynvpn-tunnel --test live -- --ignored    # a handshake with a production server
```

The servers answer the test account's handshakes but carry none of its
traffic. To see traffic go through a tunnel, run the test server: a
WireGuard server with real Internet access behind it (userspace NAT, no
root), which prints a configuration to import in the app.

```sh
cargo run -p kynvpn-tunnel --example testserver -- 10.0.2.2 > test.conf   # 10.0.2.2: the Android emulator's host
adb push test.conf /sdcard/Download/
```

## Packaging

With Stipple's packaging tool (`cargo install stipple`), in `app/`:

```sh
cargo stipple android                         # .aab for Google Play, and a universal APK
cargo stipple android --abi arm64-v8a --features test-token   # a development build
cargo stipple ios --bin kynvpn                # .app and .ipa (the other bin is the extension)
```

It reads `[package.metadata.stipple]` in `app/Cargo.toml`. The Android
build needs the SDK (`ANDROID_HOME`), an NDK and a JDK; signing keys come
from the environment (see Stipple's `docs/packaging.md`). The `test-token`
feature adds a "Use the test account" button to the sign-in screen, for
development builds only.

`adb logcat -s kynvpn` shows what the tunnel is doing on Android.

### iOS

The tunnel runs in a Packet Tunnel extension (`PlugIns/Tunnel.appex`),
which only a device runs. Both app ids (`com.kynvpn.app`,
`com.kynvpn.app.tunnel`) need the Network Extensions capability and the
app group `group.com.kynvpn.app` in the developer account, and a
provisioning profile each:

```sh
STIPPLE_IOS_SIGN_IDENTITY="Apple Development: …" \
STIPPLE_IOS_PROVISIONING_PROFILE=app.mobileprovision \
STIPPLE_IOS_PROVISIONING_PROFILE_TUNNEL=tunnel.mobileprovision \
    cargo stipple ios --bin kynvpn
```

Or let Xcode sign, with the account under Xcode > Settings > Accounts: it
makes the app ids (with the Network Extensions capability and the app
group) and the profiles in the team by itself. `STIPPLE_IOS_UPLOAD=1` then
sends the build to App Store Connect instead of writing the `.ipa`, once
the app's record exists there:

```sh
STIPPLE_IOS_TEAM_ID=VMDDRAJZ7W cargo stipple ios --bin kynvpn
STIPPLE_IOS_TEAM_ID=VMDDRAJZ7W STIPPLE_IOS_UPLOAD=1 cargo stipple ios --bin kynvpn
```

The simulator runs the app but not the tunnel:

```sh
cargo stipple ios --bin kynvpn --simulator --features test-token
SIMCTL_CHILD_KYNVPN_TEST=signin,connect xcrun simctl launch booted com.kynvpn.app
SIMCTL_CHILD_KYNVPN_TUNNEL_SELFTEST=1 xcrun simctl spawn booted "…/Tunnel.appex/tunnel"
```

## License

GPL-3.0-or-later, like the Kyn VPN desktop client. See [LICENSE](LICENSE).
