# What the stores ask

What a submission of the app needs beyond the build: the listing's text, and
the declarations a VPN app makes. The statements about the app are true of
this repository; anything about the service itself (what the servers log,
prices, terms) is the service's to state, at https://www.kynvpn.com/.

## The listing

**Name:** Kyn VPN

**Short description** (Google Play, 80 characters at most):

> Kyn VPN for your phone: WireGuard, one tap to connect, always on if you like.

**Description:**

> Kyn VPN sends your phone's traffic through an encrypted WireGuard tunnel to
> the location you choose.
>
> - One tap to connect. "Automatic" picks the fastest location for you; keep
>   the ones you use as favourites.
> - Stays connected: the tunnel follows you from Wi-Fi to mobile data and
>   back, and comes back by itself when the network does.
> - Always-on and kill switch: let the system keep the VPN on and block
>   traffic outside it.
> - Your rules: choose apps that bypass the VPN (Android), keep printers and
>   other devices on your Wi-Fi reachable, use your own DNS servers.
> - On and off from Quick Settings (Android).
> - Bring your own server: import a WireGuard configuration file and use the
>   app with it, with no account.
> - Open source (GPL-3.0): https://github.com/Shells-com/kynvpn-mobile
>
> A Kyn VPN account is needed to use Kyn VPN's servers.

The app is in 18 languages (see `app/Cargo.toml`); the listing can be
translated into the same ones. Screenshots of every screen in every language
come from the tests:

```sh
KYNVPN_SCREENSHOTS=shots cargo test -p kynvpn --test languages
```

They are 390×760 and drawn without a device's frame or fonts; the stores
want their own sizes, taken on a device or an emulator.

## Google Play

- **Signing.** `cargo stipple android` signs the bundle with the upload key
  in `STIPPLE_ANDROID_KEYSTORE` (with `_PASSWORD` and `_KEY_ALIAS`). CI does
  when the repository has the secrets `ANDROID_KEYSTORE` (the keystore in
  base64), `ANDROID_KEYSTORE_PASSWORD` and `ANDROID_KEY_ALIAS`.
- **VPN service.** The app's core purpose is a VPN, which is what Play's
  policy on `VpnService` requires of an app that uses it; the app
  declaration form in the Play Console says so.
- **Foreground service.** `KynVpnService` is of the type `systemExempted`,
  which Android reserves for (among others) VPN apps the user set up in the
  system's settings. The Console asks for the type and its reason.
- **Permissions.** `INTERNET`, `ACCESS_NETWORK_STATE`, `FOREGROUND_SERVICE`,
  `FOREGROUND_SERVICE_SYSTEM_EXEMPTED`, `POST_NOTIFICATIONS`. The list of
  apps for split tunnelling comes from a `<queries>` element for launcher
  activities, not from `QUERY_ALL_PACKAGES`.
- **Data safety.** What leaves the phone, all of it over TLS, to Kyn VPN's
  own servers:
  - the account's user name (or email) and password, when signing in, for
    an access token that the app keeps in the Android Keystore;
  - that token, to read the account's status and to register a WireGuard
    public key with the server being connected to (a new key for each
    connection; the private key never leaves the phone).

  The app has no analytics, no advertising and no third-party SDK. It keeps
  its settings on the phone.

## App Store

- **Identifiers and capabilities.** The app ids `com.kynvpn.app` and
  `com.kynvpn.app.tunnel`, both with the Network Extensions capability
  (Packet Tunnel) and the app group `group.com.kynvpn.app`, and a
  provisioning profile for each (`README.md` has the build command).
- **Guideline 5.4 (VPN apps).** The app uses the `NEVPNManager` family of
  APIs (`NETunnelProviderManager`) and must be offered by a developer
  account enrolled as an organization. What user data is collected and how
  it is used has to be said on a screen of the app before the service is
  used: the sign-in screen says it, with links to the privacy policy and
  the terms (which are also under Settings, About).
- **Export compliance.** `uses-encryption = false` in `app/Cargo.toml`
  (`ITSAppUsesNonExemptEncryption`): the publisher declares the app exempt,
  as it has standard, published algorithms only (WireGuard's
  ChaCha20-Poly1305, Curve25519 and BLAKE2s). With `true`, App Store Connect
  refuses an upload that has no export compliance code.
- **Privacy details.** The same as Play's data safety above: account
  credentials and an identifier (the token), used for the app's function,
  linked to the account, not used for tracking.
