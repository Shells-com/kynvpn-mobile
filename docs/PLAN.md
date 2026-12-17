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
- [ ] A Linux test harness: the engine on a real TUN (pktkit `tuntap`) against
      a real WireGuard server, in CI under a network namespace.

### M2: Android (done, tested on an API 35 emulator)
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
- [ ] Quick Settings tile (`TileService`).
- [ ] A physical device; Android 7 to 11 (before Android 12 Stipple learns
      the `JavaVM` only from its own entry points, so `nativeInit` enters
      through one; a `platform::android::set_java_vm` upstream would be
      cleaner).

### M3: iOS
Blocked on stipple#69 (building the `.appex`, app groups).
- [ ] Packet Tunnel extension: a Rust executable whose principal class is an
      `NEPacketTunnelProvider` subclass registered with the Objective-C runtime;
      `setTunnelNetworkSettings`, the utun fd (`FdTun::with_af_header`) or
      `packetFlow`, start the engine.
- [ ] `NWPathMonitor` in the extension → `Tunnel::rebind`.
- [ ] `IosVpnControl`: `NETunnelProviderManager` load/save/start/stop,
      status from `NEVPNStatusDidChange`.
- [ ] Configuration handed to the extension through the app group; the
      private key through a shared keychain access group (stipple#70).
- [ ] On-demand rules (the iOS take on always-on); `includeAllNetworks`
      for a kill switch.
- [ ] Testing on physical devices (Network Extensions don't run in the
      simulator).

### M4: Account and servers (done)
- [x] The account API, the signed server list and key registration
      (`kynvpn-core::api`), checked against production by the live tests.
- [x] Sign-in with a user name and password; the token in the secure store.
- [x] Location picker with latency and favourites; "Automatic" takes the
      fastest.
- [ ] Browser sign-in (deep link back), if the account system grows one.

### M5: Product
- [x] Settings: custom DNS, LAN access, split tunnelling on Android, the
      kill switch (Android's lockdown setting).
- [x] Offline state in the UI.
- [x] Import a `wg-quick` file (document picker, or pasted).
- [x] Localization: English, French, Japanese.
- [ ] Brand assets (the icon is a placeholder), the desktop client's other
      languages.
- [ ] Store listings, signing keys, CI for both platforms.

## Upstream

All the Stipple and pktkit tickets filed while scaffolding are closed and
released (Stipple 0.0.10, pktkit 0.1.14). Found since, in Stipple 0.0.10:

- `permission::request(Permission::Notifications)` never asks on Android
  13 and later: notifications report as disabled until they are allowed,
  which it takes for a refusal. The app asks through the activity itself
  (`KynVpnService.askNotifications`).
- A process started for a service has no `JavaVM` in Stipple before
  Android 12 (see M2).
