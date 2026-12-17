//! The client against the production API, with the test token the backend
//! hands out for this (`Network/VPN/Token:test`). Not run by default:
//!
//! ```sh
//! cargo test -p kynvpn-core --test live -- --ignored
//! ```
//!
//! It registers one throwaway WireGuard key on one server, as the desktop
//! client's `tests/live-api/check.py` does.

use kynvpn_core::http::{Https, Request, Transport};
use kynvpn_core::store::{MemorySecrets, Store};
use kynvpn_core::{Api, ApiError, Token, VpnError, connect};
use std::sync::Arc;

fn test_token() -> Token {
    let resp = Https
        .send(&Request::get(
            "https://ws.atonline.com/_special/rest/Network/VPN/Token:test",
        ))
        .expect("the token endpoint answers");
    let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
    Token::new(v["data"]["token"].as_str().expect("a token"))
}

#[test]
#[ignore = "talks to the production API"]
fn account_list_and_key_registration() {
    let api = Api::new(Arc::new(Https));

    assert_eq!(
        api.login("kyn-mobile-check@example.invalid", "x"),
        Err(ApiError::Unauthorized)
    );
    assert_eq!(
        api.account(&Token::new("deadbeef")),
        Err(ApiError::Unauthorized)
    );

    let token = test_token();
    let account = api.account(&token).unwrap();
    assert!(account.active, "{account:?}");
    assert!(!account.username.is_empty());

    let (list, raw) = api.server_list().unwrap();
    assert!(list.available().count() > 0);

    // The whole path the VPN service takes, from an empty store.
    let dir = std::env::temp_dir().join(format!("kynvpn-live-{}", std::process::id()));
    let store = Store::new(&dir, Arc::new(MemorySecrets::default()));
    store.set_token(&token).unwrap();
    store.save_server_list(&raw).unwrap();
    let p = connect::prepare(&store, &api, &connect::tcp_probe).unwrap();
    println!("{} ({:?}) at {:?}", p.location, p.country, p.endpoint);
    assert!(p.endpoint.is_some());
    assert_eq!(p.config.addresses.len(), 1);
    assert!(!p.config.dns.is_empty());

    // A token the servers don't know is refused there too.
    store.set_token(&Token::new("deadbeef")).unwrap();
    assert_eq!(
        connect::prepare(&store, &api, &connect::tcp_probe),
        Err(VpnError::SignedOut)
    );
    let _ = std::fs::remove_dir_all(dir);
}
