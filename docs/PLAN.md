# kynvpn-mobile: architecture and plan

## Architecture

```
┌──────────────── app (Stipple UI) ────────────────┐
│ screens · settings · VpnControl                  │
└───────┬──────────────────────────────────┬───────┘
        │ Android: JNI                     │ iOS: NETunnelProviderManager
┌───────▼─────────────────┐    ┌───────────▼───────────────────┐
│ KynVpnService (Java,    │    │ Packet Tunnel extension       │
│ app/android)            │    │ (Tunnel.appex, app/src/bin)   │
│ VpnService.Builder,     │    │ NEPacketTunnelProvider        │
│ protect(), foreground   │    │                               │
│ notification            │    │                               │
└───────┬─────────────────┘    └───────────┬───────────────────┘
        └──────────────┬───────────────────┘
          ┌────────────▼────────────┐
          │ kynvpn-tunnel           │  Session: keeps a tunnel up.
          │ (session, engine)       │  Engine: pktkit wg::Handler between
          └────────────┬────────────┘  the TUN fd and a UDP socket
          ┌────────────▼────────────┐
          │ kynvpn-core             │  keys, TunnelConfig, the account API,
          │                         │  the server list, settings, secrets
          └─────────────────────────┘
```

- The tunnel never runs in the UI. On Android it lives in our `VpnService`,
  which outlives the activity and is what "always-on VPN" starts at boot. On
  iOS it lives in the Packet Tunnel extension, a separate process.
- The service decides what to connect to by itself, from the settings and
  secrets in the `Store`: it has to, when the system starts it with no UI.
  The UI saves settings and asks the service to connect; it never hands it
  a configuration.
- One `Session` per service process keeps the tunnel up: it registers a
  fresh key with a server for each connection, moves to another server when
  one doesn't answer, follows network changes, and waits while there is no
  network. Only what the user has to fix stops it (signed out, the OS
  refusing the interface).
- While it reconnects, the old tunnel interface stays in place, so traffic
  waits rather than leaving outside the VPN.
- Stipple stays a generic UI framework. The VPN platform code (the
  `VpnService` subclass, the `NEPacketTunnelProvider`) belongs to this
  repository; Stipple packages it and hosts it.
- pktkit's `wg::Handler` is used directly, not `wg::Server`/`Adapter`: we own
  the socket (to protect it, and to swap it on network change) and the timer
  loop (it sleeps until the handler's next deadline, so an idle tunnel
  doesn't wake the phone).

### The backend

The same as the desktop client's (`tests/live-api/check.py` there):

- `POST https://ws.atonline.com/_rest/Network/VPN:apiV2?resource=/token`
  with a user name and password gives a token; `/account` describes the
  account; `/expire_token` signs the token out.
- `https://ip.kynvpn.com/vpninfo/servers/v6` is the server list, signed
  with Ed25519; the app verifies it before use, and again when it reads its
  cached copy.
- `https://<server>:<port>/addKey?pubkey=…&pt=<token>`, on the VPN server
  itself (reached at its listed address, its certificate checked against
  its listed name), registers a WireGuard public key and answers with the
  tunnel's address, the server's key and the DNS server.

The private key is made on the device for each connection and never leaves
it. The account token and an imported configuration are kept in the
platform's secure store (Android Keystore, iOS Keychain), not in files.

### IPv6

The servers carry IPv4 only. IPv6 is still routed into the tunnel so it
doesn't leave beside it: Android does this itself (an address family the
VPN has no address in is made unreachable), and elsewhere the engine answers
IPv6 packets with ICMPv6 "no route", so apps fall back to IPv4 at once
instead of waiting for a timeout.

## Milestones

### M0: Scaffold (done)
Workspace, core model with `wg-quick` import, engine with a localhost
handshake test, Stipple app with a preview controller. Builds for
`aarch64-linux-android` and `aarch64-apple-ios`.

### M1: Engine for production (done)
- [x] Event-driven timers: the timer thread sleeps until
      `Handler::next_timer_deadline`, and the I/O threads block on their
      descriptors with a wake pipe, so an idle tunnel doesn't wake up at all.
- [x] Counters and last handshake from pktkit.
- [x] A lost session is handshaken again when there is traffic; the endpoint
      can be changed (`Tunnel::set_endpoint`) after resolving it again;
      IPv6 endpoints.
- [ ] Batch reads and writes (`recvmmsg`/`sendmmsg` on Android) if profiling
      on a phone calls for it.
- [x] A Linux test harness: the engine on a real TUN device against the
      kernel's WireGuard in a network namespace, with the system's TCP/IP on
      both sides (`crates/kynvpn-tunnel/tests/linux_tun.rs`, run as root in
      CI): ping, a full-size packet, 8 MiB of TCP each way.

### M2: Android (done, tested on emulators: Android 8, 11, 13 and 15)
- [x] `KynVpnService extends VpnService`: native methods into the `.so`;
      `Builder` from the session's interface (addresses, routes, DNS, MTU),
      `establish()`, `protect()` the UDP socket.
- [x] Consent: `VpnService.prepare()` and its result.
- [x] Foreground service notification (type `systemExempted`) with
      "Disconnect"; the notification permission on Android 13; `onRevoke`.
- [x] Network changes in the service (a `NetworkCallback` on the networks
      that aren't VPNs) → a new socket and a handshake.
- [x] Always-on VPN: the service starts with no activity, from
      `SERVICE_INTERFACE`, at boot. Lockdown ("Block connections without
      VPN") is the system's; the settings screen links to it.
- [x] Per-app split tunnelling (`addDisallowedApplication`).
- [x] Quick Settings tile (`KynTileService`): on and off without the app,
      also when the app isn't running; it opens the app when the VPN's
      consent is still to be given.
- [x] Before Android 12: on Android 8 and 11 emulators the tile starts the
      service in a process with no activity, which reads the account's
      token and connects (Stipple has the `JavaVM` from `JNI_OnLoad`).
- [x] The oldest Android is 8.0 (`min-sdk = 26`). On Android 7 the app
      starts and signs in but can't ask for the VPN's consent, as
      Stipple's own classes don't load there (stipple#111).
- [ ] A physical device.

### M3: iOS (written; builds and packages; not yet run on a device)
Network Extensions don't run in the simulator, so the tunnel itself has
never run on iOS. What has: the app in the simulator (sign-in, the token in
the Keychain through the shared access group, the VPN manager reached and
its refusal shown), and the extension's self-test there
(`KYNVPN_TUNNEL_SELFTEST=1`: the class registers and answers its selectors,
the network settings are accepted by their classes, the shared container
is found).
- [x] Packet Tunnel extension (`app/src/ios/provider.rs`): a
      `NEPacketTunnelProvider` subclass registered with the Objective-C
      runtime; `setTunnelNetworkSettings`; the utun fd
      (`FdTun::with_af_header`); the same `Session` as Android.
- [x] `nw_path_monitor` in the extension → a new socket and a handshake.
- [x] `IosVpn` (`app/src/vpn/ios.rs`): `NETunnelProviderManager`
      load/save/start/stop, status from `NEVPNStatusDidChange`, the status
      file in the app group, and messages to the running extension.
- [x] Settings and the status through the app group's container; secrets
      through the app group as keychain access group.
- [x] On-demand rules; `includeAllNetworks` as the kill switch;
      `excludeLocalNetworks` for LAN access.
- [x] Signed for the store: Xcode made the app ids `com.kynvpn.app` and
      `com.kynvpn.app.tunnel` (Network Extensions, the app group
      `group.com.kynvpn.app`) and their profiles in the E Shells Inc. team
      (`STIPPLE_IOS_TEAM_ID=VMDDRAJZ7W cargo stipple ios --bin kynvpn`).
- [ ] The upload (`STIPPLE_IOS_UPLOAD=1`): App Store Connect has no app
      record for `com.kynvpn.app` yet, and one can only be made on its
      website.
- [ ] **A device** (through TestFlight once uploaded). Expect to fix things
      there: the block and message signatures were written from the
      headers, not run.
- [ ] The extension's memory under load (iOS allows it about 50 MB).

### M4: Account and servers (done)
- [x] The account API, the signed server list and key registration
      (`kynvpn-core::api`), checked against production by the live tests.
- [x] Sign-in with a user name and password; the token in the secure store.
- [x] Location picker with latency and favourites; "Automatic" takes the
      fastest.
- [ ] Sign-in by a link sent by email. The backend has the desktop
      client's `login_link`, but the desktop client keeps it off (no
      `email_login` flag in its release channel), so the app doesn't offer
      it either.

### M5: Product
- [x] Settings: custom DNS, LAN access, split tunnelling on Android, the
      kill switch (Android's lockdown setting).
- [x] Offline state in the UI.
- [x] Import a `wg-quick` file (document picker, or pasted).
- [x] Localization: English, French, Japanese.
- [x] The brand's icon, redrawn as vectors from the desktop client's
      (`app/icons`; one colour for Android's themed icons, the status bar
      and the tile).
- [x] The desktop client's languages: 17 offered, Arabic among them
      (mirrored; the app gives Stipple the system's Arabic font).
      `tests/languages.rs` walks the app in each and checks that nothing
      runs off the screen or over other text.
- [ ] Thai: translated, with its line breaking; not offered, as Stipple
      puts the vowels and tone marks beside their letters with Android's
      font (stipple#110).
- [x] CI for both platforms (`.github/workflows/ci.yml`): tests, lints,
      the Linux TUN test, the Android bundle and APK (signed with the
      upload key when the repository has it as secrets), the iOS app, whose
      simulator build is launched.
- [x] What the stores ask (`docs/STORE.md`): the listing's text and the
      declarations a VPN app makes.
- [ ] An upload key for Google Play, and the app's records in the Play
      Console and in App Store Connect.

## Upstream

Nothing is waited for. What the scaffold needed shipped in Stipple 0.0.10
(stipple#67 to #72) and pktkit 0.1.14 (pktkit-rs#12 to #14); what was
found while building the app shipped in Stipple 0.0.11, and the workarounds
for it are gone:

| Ticket | What | Now |
|---|---|---|
| [stipple#103](https://github.com/KarpelesLab/stipple/issues/103) | Android 13+: `permission::request(Notifications)` never asked | The app asks through it |
| [stipple#104](https://github.com/KarpelesLab/stipple/issues/104) | A service-only process had no `JavaVM` in Stipple before Android 12 | `JNI_OnLoad` calls `platform::android::set_java_vm` |
| [stipple#105](https://github.com/KarpelesLab/stipple/issues/105) | A simulator build with a restricted entitlement didn't launch | Launches as packaged |

Found with the other languages, open, and worked around where that is
possible:

| Ticket | What | Meanwhile |
|---|---|---|
| [stipple#108](https://github.com/KarpelesLab/stipple/issues/108) | Full-width punctuation in Japanese and Chinese has no width, and what follows is drawn over it | `ui/text.rs` gives each mark its square back in text it lays out; labels and placeholders avoid such marks mid-line |
| [stipple#109](https://github.com/KarpelesLab/stipple/issues/109) | Text wraps at spaces only: not in Japanese, Chinese or Thai | `ui/text.rs` lays such text out as a wrapping row of the pieces a line may break between (Thai from a word list, `i18n/th.words`) |
| [stipple#110](https://github.com/KarpelesLab/stipple/issues/110) | No font for Arabic or Thai on Android; with one, Thai's marks are misplaced | `platform::font()` adds the system's Arabic font; Thai is left out of the list (`i18n.rs`, `Cargo.toml`) |
| [stipple#111](https://github.com/KarpelesLab/stipple/issues/111) | On Android 7 Stipple's run-time classes don't load: no activity results, so no VPN consent | `min-sdk = 26` |
