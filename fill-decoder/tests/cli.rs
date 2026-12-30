//! Runs `decode-tx` the way the Python example does.
#![cfg(feature = "cli")]

use base64::{engine::general_purpose::STANDARD, Engine as _};
use std::io::{Read, Write};
use std::process::{Command, Output};

// REAL_TX2 of lib.rs: the taker sells 4 lots into a level of 1000, and the quote mint is entry 40
// of a lookup table
const TX: &str = "AlPlBOM0/PJtMdGe0Umk2ZL+l83VLIZlnto+clZr77+LZpMHjFOMhyn8d9paVwW2MUB5yfiVF9rQoqDX+HdVZgQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgAIBBQuWmpufqjVYZfnyuFyDIYJfGWS2mAfjxKCUSfgP6ocw/3bk5le5izsp4223iXZnE4grlusUmzXQL4KHUihpkIa4FRxK4rsywvjpGrtIXvcwlTqIfhWBjuSSKYumfXogybHMphZItU08AEZ6ahGHYgLn6pzxnUhwhDZJYTR1tfeVfdtjecj/osn4Wsppt6OzLN+qBRRBwfnZU+16g1g0LNZ01wzdbD2DjJmsVeUGo84syt1HfCXTCpDzC/xmIqVkziGGVoqJoXHQv3NrqnA8ud4Fpk5exDk5GSvBfPxu23BzewMGRm/lIRcy/+ytunLDm+e8jOW7xfcSayxDmzpAAAAACeTUjwGeOKmNaN8QhVjkQuAyPqrOdqWbR2vIsdN/sy4EedVb8jHAbu50xW7OaBUH/bGy3qP0jlECsc2iVrwTjwan1RcYe9FmNdrUBFX9wsDBJMaPIVZ1pdu6y18IAAAASNIEZ4DY6P0pwzwN89l81A/PZUIvzSKvmhMEoq6GJccDBwAFAjrVAAAHAAkDQCsAAAAAAAAJFwACAwYMDg4JCwkIAAECAwQFBgwODgoNWLtk+swxxK8UAAk9AAAAAADYNAwAAAAAADIAAAAAAAEAAAB4ASwAAACVbp1pAAAAAAEAAAAAAAAAQEIPAAAAAAABAAAANg0DAAAAAADoAwAAAAAAABAnAAEBKb+VBypPvwTfcXWT5zi8zCEnKBXCRxqA2fn1VbDUhCUABAAoAhQ=";
// The same swap as version 1, which has no lookup tables
const TX_V1: &str = "gQIBCB8AAABI0gRngNjo/SnDPA3z2XzUD89lQi/NIq+aEwSiroYlxwEOlpqbn6o1WGX58rhcgyGCXxlktpgH48SglEn4D+qHMP925OZXuYs7KeNtt4l2ZxOIK5brFJs10C+Ch1IoaZCGuBUcSuK7MsL46Rq7SF73MJU6iH4VgY7kkimLpn16IMmxzKYWSLVNPABGemoRh2IC5+qc8Z1IcIQ2SWE0dbX3lX3XDN1sPYOMmaxV5QajzizK3Ud8JdMKkPML/GYipWTOIdtjecj/osn4Wsppt6OzLN+qBRRBwfnZU+16g1g0LNZ0BHnVW/IxwG7udMVuzmgVB/2xst6j9I5RArHNola8E48Gp9UXGHvRZjXa1ARV/cLAwSTGjyFWdaXbustfCAAAAAbd9uHXZaGT2cvhRs7reawctIXtX1s3kTqM9YV+/wCpCeTUjwGeOKmNaN8QhVjkQuAyPqrOdqWbR2vIsdN/sy4K8cNDIYjKOmNRNaE6GJUazr0p5qwu7Tj5Hm3Rsjs8V4ZWiomhcdC/c2uqcDy53gWmTl7EOTkZK8F8/G7bcHN7tD/6J/XX9kp0wJsfKVh53ksJqzbfyd1RSzIap7OM5ejG+nrzvtutOj1l82qryXQxsbvkwtL24OR8pgIDRS9dYYgTAAAAAAAAwFwVAAAAAAQAAAQABhdYAAACAwsNCAgGDAYJAAECAwUECw0ICAcKu2T6zDHErxQACT0AAAAAANg0DAAAAAAAMgAAAAAAAQAAAHgBLAAAAJVunWkAAAAAAQAAAAAAAABAQg8AAAAAAAEAAAA2DQMAAAAAAOgDAAAAAAAAECcAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const MAKER: &str = "917Yp1mesMs14d32kDwH4uNocdhuB67QzzaYKezkjy4B";
const MCT: &str = "A3QAoKnf3jFcCfTGvEpE7KVBMZqXQJwvwt6Uc4UExkDp";
const USDC: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";

fn decode_tx(args: &[&str], rpc_url: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_decode-tx"));
    command.args(args).env("RPC_URL", rpc_url).output().unwrap()
}

/// The Python example decides with the exit code and these values.
#[test]
fn reports_the_fill_and_fails_for_a_key_that_is_not_exclusive() {
    let rpc = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let rpc_url = format!("http://{}", rpc.local_addr().unwrap());
    std::thread::spawn(move || {
        let usdc = bs58::decode(USDC).into_vec().unwrap();
        let table = STANDARD.encode([vec![0; 56 + 40 * 32], usdc].concat());
        let table = serde_json::json!({"data": [table, "base64"]});
        // The first answer does not know the table
        let answers = [serde_json::Value::Null, table.clone(), table];
        for (socket, value) in rpc.incoming().zip(answers) {
            let body = serde_json::json!({"result": {"value": [value]}}).to_string();
            let mut socket = socket.unwrap();
            let _ = socket.read(&mut [0; 4096]).unwrap();
            let head = format!("connection: close\r\ncontent-length: {}", body.len());
            write!(socket, "HTTP/1.1 200 OK\r\n{head}\r\n\r\n{body}").unwrap();
        }
    });

    let output = decode_tx(&["--base64", TX, "--check", MAKER, "--json"], &rpc_url);
    assert_eq!(output.status.code(), Some(1));
    let reason = String::from_utf8(output.stderr).unwrap();
    assert!(reason.contains("unresolved"), "{reason}");

    for (tx, key, code) in [
        (TX, MAKER, 0),
        (TX, "somebody else", 1),
        (TX_V1, MAKER, 0),
        (TX_V1, "somebody else", 1),
    ] {
        let output = decode_tx(&["--base64", tx, "--check", key, "--json"], &rpc_url);
        assert_eq!(output.status.code(), Some(code));
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(json["exclusivity"][0]["is_exclusive"], code == 0);
        assert_eq!(json["fills"].as_array().unwrap().len(), 1);
        let entry = &json["fills"][0];
        assert_eq!(entry["fill"]["taker_side"], "Ask");
        assert_eq!(entry["fill"]["expire_at"], 1_771_925_141);
        assert_eq!(entry["fill"]["tick_size_qpb"], 1);
        assert_eq!(entry["fill"]["lot_size_base"], 1_000_000);
        assert_eq!(entry["fill"]["analysis"]["total_lots_filled"], 4);
        let levels = serde_json::json!([{ "px_ticks": 199_990, "qty_lots": 1000 }]);
        assert_eq!(entry["fill"]["levels"], levels);
        assert_eq!(entry["mints"]["base_mint"], MCT);
        assert_eq!(entry["mints"]["quote_mint"], USDC);
        let mut accounts = entry["accounts"].as_array().unwrap().iter();
        let authority = accounts.find(|a| a["label"] == "fill_authority").unwrap();
        assert_eq!(authority["pubkey"], MAKER);
    }
}

#[test]
fn fetches_a_version_1_transaction() {
    let rpc = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let rpc_url = format!("http://{}", rpc.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut socket, _) = rpc.accept().unwrap();
        let mut request = String::new();
        while !request.ends_with('}') {
            let mut part = [0; 4096];
            let len = socket.read(&mut part).unwrap();
            request.push_str(std::str::from_utf8(&part[..len]).unwrap());
        }
        let body = serde_json::json!({"result": {"transaction": [TX_V1, "base64"]}}).to_string();
        let head = format!("connection: close\r\ncontent-length: {}", body.len());
        write!(socket, "HTTP/1.1 200 OK\r\n{head}\r\n\r\n{body}").unwrap();
        request
    });

    let output = decode_tx(&["--tx", "signature", "--json"], &rpc_url);
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["message_version"], "V1");
    // An RPC node does not return newer transactions than this
    let request = server.join().unwrap();
    assert!(
        request.contains(r#""maxSupportedTransactionVersion":1"#),
        "{request}"
    );
}

#[test]
fn knows_its_version_and_does_not_show_the_rpc_url() {
    let rpc_url = "http://127.0.0.1:1/?api-key=SECRET";
    assert!(decode_tx(&["--version"], rpc_url).status.success());
    for args in [&["--help"][..], &["--tx", "signature"]] {
        let output = decode_tx(args, rpc_url);
        let text = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
        assert!(!text.contains("SECRET"), "{text}");
    }
}
