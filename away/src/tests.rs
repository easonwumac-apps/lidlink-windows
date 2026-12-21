use super::*;
use std::time::Duration;
use tokio::time::timeout;

fn host_core() -> (Arc<Core>, mpsc::Receiver<AwayStream>) {
    let (tx, rx) = mpsc::channel(4);
    // The mailbox URL is a closed local port: nothing here may touch the production worker or public STUN servers.
    (Core::new(Identity::generate(), 0, tx, "ws://127.0.0.1:1/v1/rv/".into(), false).unwrap(), rx)
}

fn only(fingerprint: Fingerprint) -> Trusts {
    Arc::new(move |seen| *seen == fingerprint)
}

fn phone(identity: &Identity, host: Fingerprint) -> quinn::Endpoint {
    quinn::Endpoint::server(server_config(identity, only(host)).unwrap(), "127.0.0.1:0".parse().unwrap()).unwrap()
}

fn pairing() -> Pairing {
    let mut p = Pairing::new("hosthost12", "PC");
    p.device = "dev12345".into();
    p.key = vec![4; 32];
    p
}

fn call_from(fingerprint: [u8; 32], pairing: Option<&Pairing>, key: &[u8]) -> Reach {
    Reach {
        address: None,
        local: vec![],
        port: 1,
        fingerprint: Some(fingerprint.to_vec()),
        time: lidlink_core::swift_now(),
        device: pairing.map(|p| p.device.clone()),
        proof: pairing.map(|p| p.proof_of(&fingerprint, key).to_vec()),
        mapped: None,
    }
}

#[test]
fn identity_is_a_pinnable_p256_certificate() {
    let a = Identity::generate();
    let b = Identity::generate();
    assert_ne!(a.fingerprint(), b.fingerprint());
    assert_eq!(a.fingerprint(), lidlink_core::pairing::sha256(&[&a.cert_der]));
    // Same shape as `PeerIdentity.certificate`: SEQUENCE { SEQUENCE { [0] v3, serial, ... } }, valid 2020-2050.
    assert_eq!(a.cert_der[0], 0x30);
    let text = String::from_utf8_lossy(&a.cert_der);
    assert!(text.contains("lidlink") && text.contains("200101000000Z") && text.contains("491231235959Z"));
}

#[test]
fn call_proof_accepted_and_rejected() {
    let p = pairing();
    let list = [p.clone()];
    let none = HashSet::new();
    let fp = [5u8; 32];

    let good = call_from(fp, Some(&p), &p.key);
    assert_eq!(verify_call(&list, &none, &good, Some(&p.key)), Verdict::Vouched("dev12345".into()));
    assert_eq!(verify_call(&list, &none, &good, None), Verdict::Vouched("dev12345".into()));

    let mut wrong_proof = good.clone();
    wrong_proof.proof.as_mut().unwrap()[0] ^= 1;
    assert_eq!(verify_call(&list, &none, &wrong_proof, None), Verdict::Rejected);
    let mut short = good.clone();
    short.proof.as_mut().unwrap().truncate(31);
    assert_eq!(verify_call(&list, &none, &short, None), Verdict::Rejected);

    // The proof covers the fingerprint: another certificate under the same proof is refused.
    let mut swapped = good.clone();
    swapped.fingerprint = Some(vec![6; 32]);
    assert_eq!(verify_call(&list, &none, &swapped, None), Verdict::Rejected);

    let mut other_device = good.clone();
    other_device.device = Some("someone1".into());
    assert_eq!(verify_call(&list, &none, &other_device, None), Verdict::Rejected);
    assert_eq!(verify_call(&list, &none, &call_from(fp, None, &p.key), None), Verdict::Rejected);
    // Came through another pairing's mailbox.
    assert_eq!(verify_call(&list, &none, &good, Some(&[9u8; 32])), Verdict::Rejected);

    let trusted: HashSet<Fingerprint> = [fp].into();
    assert_eq!(verify_call(&list, &trusted, &call_from(fp, None, &p.key), None), Verdict::Trusted);
    assert_eq!(verify_call(&list, &trusted, &call_from([8; 32], None, &p.key), None), Verdict::Rejected);
}

#[test]
fn call_proof_under_the_previous_key() {
    let p = pairing().rekeyed(&[9; 32], 1, 0).unwrap();
    let fp = [5u8; 32];
    let old = vec![4u8; 32];
    let call = call_from(fp, Some(&p), &old);
    assert_eq!(verify_call(&[p.clone()], &HashSet::new(), &call, Some(&old)), Verdict::Vouched("dev12345".into()));
    let new_call = call_from(fp, Some(&p), &p.key);
    assert_eq!(verify_call(&[p.clone()], &HashSet::new(), &new_call, Some(&p.key)), Verdict::Vouched("dev12345".into()));
}

#[tokio::test]
async fn dialing_a_phone_opens_a_stream_and_pins_its_fingerprint() {
    let (core, _rx) = host_core();
    let phone_id = Identity::generate();
    let endpoint = phone(&phone_id, core.fingerprint);
    let address = endpoint.local_addr().unwrap();
    let (done, wait) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn({
        let host = core.fingerprint;
        async move {
            let connection = endpoint.accept().await.unwrap().await.unwrap();
            assert_eq!(peer_fingerprint(&connection), Some(host));
            let (mut send, mut recv) = connection.accept_bi().await.unwrap();
            let mut header = [0u8; 5];
            recv.read_exact(&mut header).await.unwrap();
            assert_eq!(header, HELLO);
            let mut text = [0u8; 9];
            recv.read_exact(&mut text).await.unwrap();
            assert_eq!(&text, b"to phone!");
            send.write_all(b"from phone").await.unwrap();
            let _ = wait.await;
        }
    });

    let mut stream = timeout(Duration::from_secs(5), core.dial(address, phone_id.fingerprint())).await.unwrap().unwrap();
    assert_eq!(stream.peer_fingerprint, phone_id.fingerprint());
    assert_eq!(stream.remote, address);
    stream.send.write_all(b"to phone!").await.unwrap();
    let mut text = [0u8; 10];
    timeout(Duration::from_secs(5), stream.recv.read_exact(&mut text)).await.unwrap().unwrap();
    assert_eq!(&text, b"from phone");
    done.send(()).unwrap();
    server.await.unwrap();

    // A certificate other than the expected one is refused.
    let impostor = phone(&Identity::generate(), core.fingerprint);
    let listening = impostor.clone();
    tokio::spawn(async move { while let Some(incoming) = listening.accept().await { if let Ok(connecting) = incoming.accept() { tokio::spawn(connecting); } } });
    let refused = timeout(Duration::from_secs(5), core.dial(impostor.local_addr().unwrap(), phone_id.fingerprint())).await.unwrap();
    assert!(refused.is_err());
}

#[tokio::test]
async fn trusted_phone_dialing_in_is_adopted_by_its_hello_stream() {
    let (core, mut rx) = host_core();
    core.run();
    let phone_id = Identity::generate();
    core.trust.write().unwrap().insert(phone_id.fingerprint());
    let client = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    let config = client_config(&phone_id, core.fingerprint).unwrap();
    let connection = client.connect_with(config, SocketAddr::from(([127, 0, 0, 1], core.port)), "lidlink").unwrap().await.unwrap();

    // A first stream that is not the hello is left alone; the one opening with the hello becomes the link.
    let (mut other, _) = connection.open_bi().await.unwrap();
    other.write_all(b"junk!").await.unwrap();
    let (mut send, mut recv) = connection.open_bi().await.unwrap();
    send.write_all(&HELLO).await.unwrap();
    send.write_all(b"ping").await.unwrap();

    let mut stream = timeout(Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
    assert_eq!(stream.peer_fingerprint, phone_id.fingerprint());
    let mut text = [0u8; 4];
    stream.recv.read_exact(&mut text).await.unwrap();
    assert_eq!(&text, b"ping");
    stream.send.write_all(b"pong").await.unwrap();
    recv.read_exact(&mut text).await.unwrap();
    assert_eq!(&text, b"pong");
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn unknown_phone_dialing_in_is_refused() {
    let (core, mut rx) = host_core();
    core.run();
    let stranger = Identity::generate();
    let client = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    let config = client_config(&stranger, core.fingerprint).unwrap();
    let connecting = client.connect_with(config, SocketAddr::from(([127, 0, 0, 1], core.port)), "lidlink").unwrap();
    if let Ok(Ok(connection)) = timeout(Duration::from_secs(5), connecting).await {
        let (mut send, _) = connection.open_bi().await.unwrap();
        let _ = send.write_all(&HELLO).await;
        assert!(timeout(Duration::from_secs(5), connection.closed()).await.is_ok(), "the host kept an unknown peer");
    }
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn a_call_with_a_valid_proof_is_trusted_and_dialed() {
    let (core, mut rx) = host_core();
    let phone_id = Identity::generate();
    let endpoint = phone(&phone_id, core.fingerprint);
    let phone_port = endpoint.local_addr().unwrap().port();
    let accepting = tokio::spawn(async move {
        let connection = endpoint.accept().await.unwrap().await.unwrap();
        let (_, mut recv) = connection.accept_bi().await.unwrap();
        let mut header = [0u8; 5];
        recv.read_exact(&mut header).await.unwrap();
        (header, connection)
    });
    let p = pairing();
    core.update(vec![p.clone()]);
    assert!(core.trust.read().unwrap().is_empty());

    let mut call = call_from(phone_id.fingerprint(), Some(&p), &p.key);
    call.local = vec!["127.0.0.1".into()];
    call.port = phone_port;
    core.clone().answer(call.clone(), p.key.clone()).await;

    let stream = timeout(Duration::from_secs(8), rx.recv()).await.unwrap().unwrap();
    assert_eq!(stream.peer_fingerprint, phone_id.fingerprint());
    assert!(core.trust.read().unwrap().contains(&phone_id.fingerprint()));
    let learned = std::mem::take(&mut core.state.lock().unwrap().unreported);
    assert_eq!(learned, vec![("dev12345".to_string(), phone_id.fingerprint())]);
    let (header, _connection) = timeout(Duration::from_secs(5), accepting).await.unwrap().unwrap();
    assert_eq!(header, HELLO);
    drop(stream);
}

#[tokio::test]
async fn a_call_without_a_valid_proof_or_when_stale_is_ignored() {
    let (core, mut rx) = host_core();
    let p = pairing();
    core.update(vec![p.clone()]);
    let phone_id = Identity::generate();
    let mut forged = call_from(phone_id.fingerprint(), Some(&p), &[1; 32]);
    forged.local = vec!["127.0.0.1".into()];
    core.clone().answer(forged, p.key.clone()).await;
    let mut stale = call_from(phone_id.fingerprint(), Some(&p), &p.key);
    stale.time -= 500.0;
    core.clone().answer(stale, p.key.clone()).await;
    assert!(core.state.lock().unwrap().unreported.is_empty());
    assert!(core.trust.read().unwrap().is_empty());
    assert!(timeout(Duration::from_millis(300), rx.recv()).await.is_err());
}

#[tokio::test]
async fn a_repeated_call_is_answered_once() {
    let (core, _rx) = host_core();
    let p = pairing();
    core.update(vec![p.clone()]);
    let call = call_from([3; 32], Some(&p), &p.key);
    core.clone().answer(call.clone(), p.key.clone()).await;
    core.clone().answer(call, p.key.clone()).await;
    assert_eq!(core.state.lock().unwrap().unreported.len(), 1);
}

#[tokio::test]
async fn stun_shares_the_quic_socket() {
    let (core, _rx) = host_core();
    let server = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let address = server.local_addr().unwrap();
    tokio::spawn(async move {
        let mut buffer = [0u8; 64];
        let (n, from) = server.recv_from(&mut buffer).await.unwrap();
        assert_eq!(&buffer[..2], &[0, 1]);
        assert_eq!(n, 20);
        // 203.0.113.7:40000 as an XOR-MAPPED-ADDRESS after a SOFTWARE attribute that needs padding.
        let mut response = vec![0x01, 0x01, 0x00, 0x1c, 0x21, 0x12, 0xA4, 0x42];
        response.extend_from_slice(&buffer[8..20]);
        response.extend_from_slice(&[0x80, 0x22, 0x00, 0x03, b'a', b'b', b'c', 0]);
        response.extend_from_slice(&[0x00, 0x20, 0x00, 0x08, 0x00, 0x01]);
        response.extend_from_slice(&(40000u16 ^ 0x2112).to_be_bytes());
        response.extend_from_slice(&[203 ^ 0x21, 0 ^ 0x12, 113 ^ 0xA4, 7 ^ 0x42]);
        server.send_to(&response, from).await.unwrap();
    });
    let mapped = core.stun.query(address).await.unwrap();
    assert_eq!(mapped, stun::Mapped { host: "203.0.113.7".into(), port: 40000 });
    // Nothing pending is left behind, and a silent server ends in none.
    assert!(core.stun.query(address).await.is_none());
}

#[tokio::test]
async fn mailbox_publishes_on_connect_and_hands_up_calls() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("ws://{}/v1/rv/", listener.local_addr().unwrap());
    let key = vec![4u8; 32];
    let id = rendezvous::mailbox(&key);
    let (seen_tx, seen_rx) = tokio::sync::oneshot::channel();
    let (path, token) = (format!("/v1/rv/{id}/host"), rendezvous::host_token(&key));
    let server_key = key.clone();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut head = None;
        let mut socket = tokio_tungstenite::accept_hdr_async(stream, |request: &tokio_tungstenite::tungstenite::handshake::server::Request, response| {
            head = Some((request.uri().path().to_string(), request.headers().get("x-host-token").map(|v| v.to_str().unwrap().to_string())));
            Ok(response)
        })
        .await
        .unwrap();
        let Some(Message::Text(text)) = socket.next().await.map(|m| m.unwrap()) else { panic!("no endpoint") };
        let blob = serde_json::from_str::<serde_json::Value>(text.as_str()).unwrap()["endpoint"].as_str().unwrap().to_string();
        let published = rendezvous::open(&blob, &server_key).unwrap();
        let call = rendezvous::seal(&call_from([2; 32], None, &server_key), &server_key).unwrap();
        socket.send(Message::Text(serde_json::json!({ "call": call }).to_string().into())).await.unwrap();
        let _ = seen_tx.send((head.unwrap(), published));
        while socket.next().await.is_some() {}
    });

    let (reach_tx, reach) = watch::channel(Some(Reach { address: None, local: vec!["10.0.0.2".into()], port: 4000, fingerprint: Some(vec![1; 32]), time: 1.0, device: None, proof: None, mapped: None }));
    let (call_tx, mut calls) = mpsc::unbounded_channel();
    let mailbox = Mailbox {
        id,
        key: key.clone(),
        base,
        tls: rendezvous::tls_config(),
        reach,
        kick: Arc::new(Notify::new()),
        on_call: Arc::new(move |call, key| {
            let _ = call_tx.send((call, key));
        }),
    };
    let task = tokio::spawn(mailbox.run());
    let ((seen_path, seen_token), published) = timeout(Duration::from_secs(5), seen_rx).await.unwrap().unwrap();
    assert_eq!(seen_path, path);
    assert_eq!(seen_token.as_deref(), Some(token.as_str()));
    assert_eq!(published.port, 4000);
    let (call, called_key) = timeout(Duration::from_secs(5), calls.recv()).await.unwrap().unwrap();
    assert_eq!((call.fingerprint, called_key), (Some(vec![2; 32]), key));
    drop(reach_tx);
    task.abort();
}

#[tokio::test]
async fn phones_with_odd_certificate_serials_are_still_pinned() {
    // Non-minimal (leading zero byte, not needed for a positive value) and negative INTEGER serials: webpki refuses both.
    for serial in [&[0u8, 0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC, 0xDE][..], &[0x81, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88][..]] {
        let (core, rx) = host_core();
        let phone_id = Identity::with_serial(serial);
        let endpoint = phone(&phone_id, core.fingerprint);
        let address = endpoint.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let connection = endpoint.accept().await.unwrap().await.unwrap();
            let (_send, mut recv) = connection.accept_bi().await.unwrap();
            let mut header = [0u8; 5];
            recv.read_exact(&mut header).await.unwrap();
            assert_eq!(header, HELLO);
            connection
        });
        let stream = timeout(Duration::from_secs(5), core.dial(address, phone_id.fingerprint())).await.unwrap().unwrap();
        assert_eq!(stream.peer_fingerprint, phone_id.fingerprint());
        let _connection = server.await.unwrap();

        // The same phone dialing in with that certificate.
        core.run();
        core.trust.write().unwrap().insert(phone_id.fingerprint());
        let (mut rx, client) = (rx, quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap());
        let config = client_config(&phone_id, core.fingerprint).unwrap();
        let connection = client.connect_with(config, SocketAddr::from(([127, 0, 0, 1], core.port)), "lidlink").unwrap().await.unwrap();
        let (mut send, _recv) = connection.open_bi().await.unwrap();
        send.write_all(&HELLO).await.unwrap();
        let adopted = timeout(Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
        assert_eq!(adopted.peer_fingerprint, phone_id.fingerprint());
    }
}
