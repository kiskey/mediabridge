//! Read-only probe: connect to one relay, REQ our discovery filter, dump raw
//! events. Publishes NOTHING.
use futures_util::{SinkExt, StreamExt};
use serde_json::json;

#[tokio::main]
async fn main() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let relay = std::env::args().nth(1).unwrap_or_else(|| "wss://relay.primal.net".into());
    let (mut ws, _resp) = tokio_tungstenite::connect_async(&relay).await.expect("connect");
    let req = json!(["REQ", "probe", {"kinds": [30078], "#t": ["mv-root"], "limit": 5}]).to_string();
    ws.send(tokio_tungstenite::tungstenite::Message::Text(req.into())).await.unwrap();
    for _ in 0..10 {
        let msg = tokio::time::timeout(std::time::Duration::from_secs(8), ws.next()).await;
        match msg {
            Err(_) => { eprintln!("(read timeout)"); break; }
            Ok(None) => break,
            Ok(Some(Err(e))) => { eprintln!("ws error: {e}"); break; }
            Ok(Some(Ok(m))) => {
                let t = match m { tokio_tungstenite::tungstenite::Message::Text(t) => t.to_string(), _ => continue };
                println!("{t}");
                let v: serde_json::Value = serde_json::from_str(&t).unwrap_or_default();
                if v.as_array().and_then(|a| a.first()).and_then(|x| x.as_str()) == Some("EOSE") { break; }
            }
        }
    }
}

