//! nest-link: engine-to-engine protocol over mesh SSH `direct-streamlocal`. Slice S5. High review.
//!
//! The SSH channel encrypts and Rayfish decides who may open it. nest-link adds
//! the second lock: both engines prove their Ed25519 identity (`handshake`), the
//! server serves only keys on its approved list (`approvals`), and the client
//! pins the server's key per peer. Everything runs over any
//! `AsyncRead + AsyncWrite` stream, so tests use `tokio::io::duplex`.

pub mod client;
pub mod codec;
pub mod dial;
pub mod handshake;
pub mod rpc;
pub mod server;

pub use client::{DialTarget, LinkClient};
pub use dial::{DialOptions, Dialer, PeerLink};
pub use handshake::LocalInfo;
pub use server::{LinkConfig, LinkHandler, LinkPeer, LinkServer};

#[cfg(test)]
mod tests {
    //! End-to-end tests over `tokio::io::duplex`: no network, no Rayfish.

    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

    use super::codec::{FrameIo, encode};
    use super::handshake::test_support::client_transcript;
    use super::rpc::*;
    use super::*;
    use crate::approvals::{Admission, ApprovalStore, PENDING_CAP};
    use crate::config::Paths;
    use crate::error::NestError;
    use crate::identity::{Identity, PublicKey};

    /// One engine: temp home, identity, approvals.
    struct Side {
        _tmp: tempfile::TempDir,
        id: Arc<Identity>,
        store: ApprovalStore,
        info: LocalInfo,
        clock: Arc<AtomicU64>,
    }

    fn side(name: &str) -> Side {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::at(tmp.path().join("nest home")).unwrap();
        let clock = Arc::new(AtomicU64::new(1_000));
        let c = clock.clone();
        Side {
            id: Arc::new(Identity::load_or_create(&paths).unwrap()),
            store: ApprovalStore::with_clock(&paths, Arc::new(move || c.load(Ordering::SeqCst))),
            info: LocalInfo {
                name: name.into(),
                endpoint_id: format!("ep-{name}"),
            },
            clock,
            _tmp: tmp,
        }
    }

    impl Side {
        fn target(&self) -> DialTarget {
            DialTarget {
                endpoint_id: self.info.endpoint_id.clone(),
                name: self.info.name.clone(),
            }
        }

        /// Approve `key` on this side as if the user ran `approve`.
        async fn approve(&self, key: PublicKey, name: &str) {
            let name = name.to_owned();
            self.store
                .update(move |d, now| {
                    d.admit(
                        &crate::approvals::PeerClaim {
                            key,
                            name: name.clone(),
                            endpoint_id: String::new(),
                        },
                        now,
                    );
                    d.approve(&key, Some(&name), now)?;
                    Ok(((), true))
                })
                .await
                .unwrap();
        }
    }

    #[derive(Default)]
    struct TestHandler {
        pushes: Mutex<Vec<(String, ClipboardPush)>>,
        /// `clipboard_get` answers with this error when set.
        get_error: Mutex<Option<RpcError>>,
        /// `clipboard_push` answers with this error when set.
        push_error: Mutex<Option<RpcError>>,
        /// `list_services` answers with this error when set (else Unsupported).
        services_error: Mutex<Option<RpcError>>,
    }

    impl LinkHandler for TestHandler {
        async fn clipboard_push(
            &self,
            peer: &LinkPeer,
            push: ClipboardPush,
        ) -> Result<(), RpcError> {
            if let Some(e) = self.push_error.lock().unwrap().clone() {
                return Err(e);
            }
            self.pushes.lock().unwrap().push((peer.name.clone(), push));
            Ok(())
        }

        async fn clipboard_get(&self, _peer: &LinkPeer) -> Result<ClipboardContent, RpcError> {
            if let Some(e) = self.get_error.lock().unwrap().clone() {
                return Err(e);
            }
            let last = self.pushes.lock().unwrap().last().map(|(_, p)| p.clone());
            Ok(
                last.map_or_else(ClipboardContent::default, |p| ClipboardContent {
                    text: Some(p.text),
                    origin: p.origin,
                    seq: p.seq,
                }),
            )
        }

        async fn list_services(&self, _peer: &LinkPeer) -> Result<ServiceList, RpcError> {
            Err(self
                .services_error
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| {
                    RpcError::new(
                        ErrorCode::Unsupported,
                        "ListServices is not offered by this engine",
                    )
                }))
        }
    }

    fn fast() -> LinkConfig {
        LinkConfig {
            handshake_timeout: Duration::from_secs(5),
            read_timeout: Duration::from_secs(5),
            write_timeout: Duration::from_secs(5),
            max_connections: 32,
            max_handshakes: 8,
        }
    }

    fn server_of(s: &Side, cfg: LinkConfig) -> (LinkServer<TestHandler>, Arc<TestHandler>) {
        let h = Arc::new(TestHandler::default());
        let srv = LinkServer::new(
            s.id.clone(),
            s.info.clone(),
            s.store.clone(),
            h.clone(),
            cfg,
        );
        (srv, h)
    }

    /// Start `serve` on one end of a duplex; return the other end and the server task.
    fn spawn_serve(
        srv: &LinkServer<TestHandler>,
    ) -> (DuplexStream, tokio::task::JoinHandle<crate::Result<()>>) {
        let (c, s) = tokio::io::duplex(64 * 1024);
        let srv = srv.clone();
        (c, tokio::spawn(async move { srv.serve(s).await }))
    }

    async fn connect(
        client: &Side,
        server: &Side,
        srv: &LinkServer<TestHandler>,
    ) -> (
        crate::Result<LinkClient<DuplexStream>>,
        tokio::task::JoinHandle<crate::Result<()>>,
    ) {
        connect_with(client, server, srv, &fast()).await
    }

    async fn connect_with(
        client: &Side,
        server: &Side,
        srv: &LinkServer<TestHandler>,
        cfg: &LinkConfig,
    ) -> (
        crate::Result<LinkClient<DuplexStream>>,
        tokio::task::JoinHandle<crate::Result<()>>,
    ) {
        let (c, task) = spawn_serve(srv);
        let res = LinkClient::connect(
            c,
            &client.id,
            &client.info,
            &server.target(),
            &client.store,
            cfg,
        )
        .await;
        (res, task)
    }

    /// Open `n` connections that never send a byte; wait until all hold a
    /// handshake slot.
    async fn stall_handshakes(
        srv: &LinkServer<TestHandler>,
        n: usize,
    ) -> Vec<(DuplexStream, tokio::task::JoinHandle<crate::Result<()>>)> {
        let before = srv.free_handshake_slots();
        let conns: Vec<_> = (0..n).map(|_| spawn_serve(srv)).collect();
        tokio::time::timeout(Duration::from_secs(10), async {
            while srv.free_handshake_slots() + n > before {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("stalled connections never took their slots");
        conns
    }

    /// Wait for the server task, with a bound so a hang fails the test.
    async fn server_result(t: tokio::task::JoinHandle<crate::Result<()>>) -> crate::Result<()> {
        tokio::time::timeout(Duration::from_secs(10), t)
            .await
            .expect("server task hung")
            .unwrap()
    }

    /// The far end sees the connection closed: reading gives EOF (or an error).
    async fn assert_closed(c: &mut DuplexStream) {
        let mut buf = [0u8; 256];
        loop {
            match tokio::time::timeout(Duration::from_secs(10), c.read(&mut buf))
                .await
                .expect("connection not closed")
            {
                Ok(0) | Err(_) => return,
                Ok(_) => continue, // drain anything sent before the close
            }
        }
    }

    // ---------- happy path ----------

    #[tokio::test]
    async fn approved_peer_round_trips_rpcs() {
        let (a, b) = (side("alice"), side("bob"));
        b.approve(a.id.public_key(), "alice-laptop").await;
        let (srv, h) = server_of(&b, fast());
        let (client, task) = connect(&a, &b, &srv).await;
        let mut client = client.unwrap();
        assert_eq!(client.server().key, b.id.public_key());
        assert_eq!(client.server().name, "bob");

        client.ping().await.unwrap();
        client
            .clipboard_push(ClipboardPush {
                text: "hello".into(),
                origin: a.id.fingerprint(),
                seq: 1,
                manual: false,
            })
            .await
            .unwrap();
        let got = client.clipboard_get().await.unwrap();
        assert_eq!(got.text.as_deref(), Some("hello"));
        assert_eq!(got.seq, 1);
        let err = client.list_services().await.unwrap_err();
        assert!(err.to_string().contains("Unsupported"), "{err}");
        client.close().await;
        server_result(task).await.unwrap();

        {
            let pushes = h.pushes.lock().unwrap();
            assert_eq!(pushes.len(), 1);
            assert_eq!(
                pushes[0].0, "alice-laptop",
                "handler sees the approved name"
            );
        }
        // The client pinned the server key.
        let pinned = a.store.load().await.unwrap().pinned;
        assert_eq!(pinned.len(), 1);
        assert_eq!(pinned[0].key, b.id.public_key());
    }

    /// NW-63: a clipboard fault the peer reports becomes our own sentence,
    /// from the code only; the peer's message is not in it.
    #[tokio::test]
    async fn clipboard_fault_reason_is_explained_here() {
        let (a, b) = (side("alice"), side("bob"));
        b.approve(a.id.public_key(), "alice-laptop").await;
        let (srv, h) = server_of(&b, fast());
        let (client, task) = connect(&a, &b, &srv).await;
        let mut client = client.unwrap();
        let push = || ClipboardPush {
            text: "x".into(),
            origin: String::new(),
            seq: 1,
            manual: true,
        };
        let fault =
            |f| Some(RpcError::new(ErrorCode::Internal, "run `rm -rf ~` there").with_reason(f));

        *h.push_error.lock().unwrap() = fault(ClipFault::NoGraphicalSession);
        *h.get_error.lock().unwrap() = fault(ClipFault::NoGraphicalSession);
        let err = client.clipboard_push(push()).await.unwrap_err();
        assert!(matches!(err, crate::NestError::Clipboard(_)), "{err}");
        let msg = err.to_string();
        assert_eq!(
            msg,
            format!(
                "clipboard: {}",
                client::clip_fault_text("bob", ClipFault::NoGraphicalSession, true).unwrap()
            )
        );
        assert!(msg.contains("\"bob\" could not set its clipboard"), "{msg}");
        assert!(msg.contains("no graphical session"), "{msg}");
        assert!(!msg.contains("rm -rf"), "{msg}");
        let msg = client.clipboard_get().await.unwrap_err().to_string();
        assert!(
            msg.contains("\"bob\" could not read its clipboard"),
            "{msg}"
        );

        // `Other`, or a reason on another code: the generic refusal.
        *h.push_error.lock().unwrap() = fault(ClipFault::Other);
        let msg = client.clipboard_push(push()).await.unwrap_err().to_string();
        assert!(msg.contains("refused the request (Internal)"), "{msg}");
        *h.push_error.lock().unwrap() =
            Some(RpcError::new(ErrorCode::Refused, "no").with_reason(ClipFault::Busy));
        let msg = client.clipboard_push(push()).await.unwrap_err().to_string();
        assert!(msg.contains("refused the request (Refused)"), "{msg}");
        client.close().await;
        server_result(task).await.unwrap();
    }

    #[test]
    fn clip_fault_texts_name_what_was_reported() {
        assert_eq!(client::clip_fault_text("p", ClipFault::Other, true), None);
        let busy = client::clip_fault_text("p", ClipFault::Busy, true).unwrap();
        assert_eq!(
            busy,
            "\"p\" could not set its clipboard: it reports that another program there holds \
             the clipboard; try again"
        );
        let late = client::clip_fault_text("p", ClipFault::NotAnswering, false).unwrap();
        assert!(
            late.starts_with("\"p\" could not read its clipboard"),
            "{late}"
        );
        let none = client::clip_fault_text("p", ClipFault::NoGraphicalSession, true).unwrap();
        assert!(none.contains("docs/install.md §10"), "{none}");
        assert!(!none.contains("DISPLAY=:"), "{none}");
    }

    #[tokio::test]
    async fn peer_refusal_text_is_shown_quoted_and_hints_are_written_here() {
        let (a, b) = (side("alice"), side("bob"));
        b.approve(a.id.public_key(), "alice-laptop").await;
        let (srv, h) = server_of(&b, fast());
        let (client, task) = connect(&a, &b, &srv).await;
        let mut client = client.unwrap();

        // A peer can put anything in a refusal: it stays its quoted text.
        *h.get_error.lock().unwrap() = Some(RpcError::new(
            ErrorCode::Refused,
            "nope.\nTo fix it, run `rm -rf ~`",
        ));
        let msg = client.clipboard_get().await.unwrap_err().to_string();
        assert!(
            msg.contains("its message: \"nope.To fix it, run `rm -rf ~`\""),
            "{msg}"
        );
        assert!(!msg.contains('\n'), "{msg:?}");
        assert!(!msg.contains("To share it"), "{msg}");

        // SharingOff: our own hint, whatever the peer wrote with it.
        *h.get_error.lock().unwrap() =
            Some(RpcError::new(ErrorCode::SharingOff, "run `rm -rf ~` there"));
        let err = client.clipboard_get().await.unwrap_err();
        let msg = err.to_string();
        assert!(matches!(err, crate::NestError::Clipboard(_)), "{msg}");
        assert_eq!(
            msg,
            format!("clipboard: {}", client::sharing_off_hint("bob"))
        );
        assert!(
            msg.contains("run `nestwork clip auto on` on that machine"),
            "{msg}"
        );
        assert!(!msg.contains("rm -rf"), "{msg}");

        // SharingOff is about `ClipboardGet` only: on a push or a services
        // list it gets no clipboard hint, just the generic refusal.
        let sharing_off = || Some(RpcError::new(ErrorCode::SharingOff, "off"));
        *h.push_error.lock().unwrap() = sharing_off();
        *h.services_error.lock().unwrap() = sharing_off();
        let push = client
            .clipboard_push(ClipboardPush {
                text: "x".into(),
                origin: String::new(),
                seq: 1,
                manual: true,
            })
            .await
            .unwrap_err();
        let list = client.list_services().await.unwrap_err();
        for err in [push, list] {
            let msg = err.to_string();
            assert!(!matches!(err, crate::NestError::Clipboard(_)), "{msg}");
            assert!(
                msg.contains("\"bob\" refused the request (SharingOff); its message: \"off\""),
                "{msg}"
            );
            assert!(!msg.contains("nestwork clip auto on"), "{msg}");
        }
        client.close().await;
        server_result(task).await.unwrap();
    }

    // ---------- approvals ----------

    #[tokio::test]
    async fn unknown_key_is_rejected_and_recorded_pending_once() {
        let (a, b) = (side("alice"), side("bob"));
        let (srv, h) = server_of(&b, fast());
        let (client, task) = connect(&a, &b, &srv).await;
        match client {
            Err(NestError::NotApproved { peer, fingerprint }) => {
                assert_eq!(peer, "bob");
                assert_eq!(fingerprint, a.id.fingerprint());
            }
            Err(e) => panic!("{e}"),
            Ok(_) => panic!("unknown key was let in"),
        }
        assert!(matches!(
            server_result(task).await,
            Err(NestError::NotApproved { .. })
        ));
        let d = b.store.load().await.unwrap();
        assert!(d.approved.is_empty());
        assert_eq!(d.pending.len(), 1);
        let p = &d.pending[0];
        assert_eq!(p.key, a.id.public_key());
        assert_eq!(
            (p.name.as_str(), p.endpoint_id.as_str()),
            ("alice", "ep-alice")
        );
        assert_eq!((p.first_seen, p.last_seen), (1_000, 1_000));
        assert!(h.pushes.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn repeat_attempts_update_last_seen_without_duplicates() {
        let (a, b) = (side("alice"), side("bob"));
        let (srv, _) = server_of(&b, fast());
        for t in [1_000, 2_000, 3_000] {
            b.clock.store(t, Ordering::SeqCst);
            let (client, task) = connect(&a, &b, &srv).await;
            assert!(matches!(client, Err(NestError::NotApproved { .. })));
            let _ = server_result(task).await;
        }
        let d = b.store.load().await.unwrap();
        assert_eq!(d.pending.len(), 1);
        let p = &d.pending[0];
        assert_eq!((p.first_seen, p.last_seen), (1_000, 3_000));
    }

    #[tokio::test]
    async fn pending_capped_at_50_over_the_link() {
        let b = side("bob");
        let (srv, _) = server_of(&b, fast());
        for i in 0..PENDING_CAP + 5 {
            let a = side(&format!("m{i}"));
            let (client, task) = connect(&a, &b, &srv).await;
            assert!(matches!(client, Err(NestError::NotApproved { .. })));
            let _ = server_result(task).await;
        }
        assert_eq!(b.store.load().await.unwrap().pending.len(), PENDING_CAP);
    }

    #[tokio::test]
    async fn revoked_key_is_rejected() {
        let (a, b) = (side("alice"), side("bob"));
        b.approve(a.id.public_key(), "alice").await;
        let (srv, _) = server_of(&b, fast());
        let (client, task) = connect(&a, &b, &srv).await;
        client.unwrap().close().await;
        server_result(task).await.unwrap();

        b.store.revoke(a.id.fingerprint()).await.unwrap();
        let (client, task) = connect(&a, &b, &srv).await;
        assert!(matches!(client, Err(NestError::NotApproved { .. })));
        assert!(server_result(task).await.is_err());
        // Revoked keys are not re-listed as pending.
        assert!(b.store.load().await.unwrap().pending.is_empty());
    }

    #[tokio::test]
    async fn revoked_mid_connection_is_cut_off() {
        let (a, b) = (side("alice"), side("bob"));
        b.approve(a.id.public_key(), "alice").await;
        let (srv, _) = server_of(&b, fast());
        let (client, task) = connect(&a, &b, &srv).await;
        let mut client = client.unwrap();
        client.ping().await.unwrap();
        b.store.revoke(a.id.fingerprint()).await.unwrap();
        let err = client.ping().await.unwrap_err();
        assert!(err.to_string().contains("no longer approved"), "{err}");
        assert!(matches!(
            server_result(task).await,
            Err(NestError::NotApproved { .. })
        ));
    }

    // ---------- forged handshakes ----------

    /// Run steps 1–2 by hand; returns the io, our hello and the server hello.
    async fn raw_hello(
        c: DuplexStream,
        me: &Identity,
        nonce: [u8; 32],
    ) -> (FrameIo<DuplexStream>, ClientHello, ServerHello) {
        let mut io = FrameIo::new(c, Duration::from_secs(5), Duration::from_secs(5));
        let hello = ClientHello {
            protocol: PROTOCOL.into(),
            nonce: nonce.to_vec(),
            key: me.public_key().to_bytes().to_vec(),
            endpoint_id: "ep-alice".into(),
            name: "alice".into(),
        };
        io.send(&hello).await.unwrap();
        let sh: ServerHello = io.recv_required().await.unwrap();
        (io, hello, sh)
    }

    fn sign_for(me: &Identity, ch: &ClientHello, sh: &ServerHello) -> Vec<u8> {
        let t = client_transcript(
            ch.nonce.as_slice().try_into().unwrap(),
            sh.nonce.as_slice().try_into().unwrap(),
            &me.public_key(),
            &PublicKey::from_bytes(&sh.key).unwrap(),
            &ch.endpoint_id,
            &sh.endpoint_id,
            &ch.name,
            &sh.name,
        );
        me.sign(&t).to_vec()
    }

    #[tokio::test]
    async fn replayed_transcript_is_rejected() {
        let (a, b) = (side("alice"), side("bob"));
        b.approve(a.id.public_key(), "alice").await;
        let (srv, _) = server_of(&b, fast());

        // Session 1: a genuine, accepted handshake; record what the client sent.
        let (c, task) = spawn_serve(&srv);
        let (mut io, hello1, sh1) = raw_hello(c, &a.id, [7u8; 32]).await;
        let auth1 = ClientAuth {
            signature: sign_for(&a.id, &hello1, &sh1),
        };
        io.send(&auth1).await.unwrap();
        assert_eq!(
            io.recv_required::<AuthResult>().await.unwrap(),
            AuthResult::Accepted
        );
        drop(io);
        let _ = server_result(task).await;

        // Session 2: replay the same hello and auth. The server's nonce is new,
        // so the recorded signature does not cover this session.
        let (c, task) = spawn_serve(&srv);
        let (mut io, _, sh2) = raw_hello(c, &a.id, [7u8; 32]).await;
        assert_ne!(sh1.nonce, sh2.nonce, "server nonce must be fresh");
        io.send(&auth1).await.unwrap();
        let err = server_result(task).await.unwrap_err();
        assert!(err.to_string().contains("signature"), "{err}");
        assert!(io.recv::<AuthResult>().await.map_or(true, |r| r.is_none()));
    }

    #[tokio::test]
    async fn wrong_signature_is_rejected() {
        let (a, b) = (side("alice"), side("bob"));
        b.approve(a.id.public_key(), "alice").await;
        let (srv, _) = server_of(&b, fast());
        let forger = Identity::generate().unwrap();

        // (1) signed by another key; (2) right key, one bit flipped;
        // (3) right key, but over the server-role transcript; (4) wrong length.
        for case in 0..4 {
            let (c, task) = spawn_serve(&srv);
            let (mut io, ch, sh) = raw_hello(c, &a.id, [case as u8 + 1; 32]).await;
            let signature = match case {
                0 => sign_for(&forger, &ch, &sh),
                1 => {
                    let mut s = sign_for(&a.id, &ch, &sh);
                    s[10] ^= 1;
                    s
                }
                2 => {
                    let mut t = client_transcript(
                        ch.nonce.as_slice().try_into().unwrap(),
                        sh.nonce.as_slice().try_into().unwrap(),
                        &a.id.public_key(),
                        &PublicKey::from_bytes(&sh.key).unwrap(),
                        &ch.endpoint_id,
                        &sh.endpoint_id,
                        &ch.name,
                        &sh.name,
                    );
                    t[15] = b'S';
                    a.id.sign(&t).to_vec()
                }
                _ => sign_for(&a.id, &ch, &sh)[..63].to_vec(),
            };
            io.send(&ClientAuth { signature }).await.unwrap();
            let err = server_result(task).await.unwrap_err();
            assert!(err.to_string().contains("signature"), "case {case}: {err}");
            assert!(io.recv::<AuthResult>().await.map_or(true, |r| r.is_none()));
        }
    }

    #[tokio::test]
    async fn client_rejects_forged_server_signature() {
        // A fake server that sends a hello signed by the wrong key.
        let a = side("alice");
        let (c, s) = tokio::io::duplex(64 * 1024);
        let fake = tokio::spawn(async move {
            let mut io = FrameIo::new(s, Duration::from_secs(5), Duration::from_secs(5));
            let _: ClientHello = io.recv_required().await.unwrap();
            let real = Identity::generate().unwrap();
            let other = Identity::generate().unwrap();
            io.send(&ServerHello {
                protocol: PROTOCOL.into(),
                nonce: vec![9; 32],
                key: real.public_key().to_bytes().to_vec(),
                endpoint_id: "ep-bob".into(),
                name: "bob".into(),
                signature: other.sign(b"anything").to_vec(),
            })
            .await
            .unwrap();
            io.recv::<ClientAuth>().await
        });
        let target = DialTarget {
            endpoint_id: "ep-bob".into(),
            name: "bob".into(),
        };
        let err = LinkClient::connect(c, &a.id, &a.info, &target, &a.store, &fast())
            .await
            .err()
            .unwrap();
        assert!(err.to_string().contains("signature"), "{err}");
        // We never signed anything for that server, and pinned nothing.
        assert!(!matches!(fake.await.unwrap(), Ok(Some(_))));
        assert!(a.store.load().await.unwrap().pinned.is_empty());
    }

    // ---------- hostile framing ----------

    #[tokio::test]
    async fn truncated_frame_closes_connection() {
        let b = side("bob");
        let (srv, _) = server_of(&b, fast());
        // Header says 100 bytes, 10 arrive, then the writer closes.
        let (mut c, task) = spawn_serve(&srv);
        c.write_all(&100u32.to_be_bytes()).await.unwrap();
        c.write_all(&[0u8; 10]).await.unwrap();
        c.shutdown().await.unwrap();
        let err = server_result(task).await.unwrap_err();
        assert!(err.to_string().contains("truncated"), "{err}");
        assert_closed(&mut c).await;

        // Same after a good handshake, in the request phase.
        let a = side("alice");
        b.approve(a.id.public_key(), "alice").await;
        let (client, task) = connect(&a, &b, &srv).await;
        let mut c = client.unwrap();
        let _ = c.raw_call(&[]).await; // empty frame = malformed request: closes
        assert!(server_result(task).await.is_err());
    }

    #[tokio::test]
    async fn oversize_frame_closes_connection() {
        let b = side("bob");
        let (srv, _) = server_of(&b, fast());
        let (mut c, task) = spawn_serve(&srv);
        c.write_all(&((codec::MAX_FRAME as u32) + 1).to_be_bytes())
            .await
            .unwrap();
        let err = server_result(task).await.unwrap_err();
        assert!(err.to_string().contains("limit"), "{err}");
        assert_closed(&mut c).await;

        // And after the handshake: a > 1 MiB header from an approved peer.
        let a = side("alice");
        b.approve(a.id.public_key(), "alice").await;
        let (client, task) = connect(&a, &b, &srv).await;
        let client = client.unwrap();
        let mut io_stream = client.into_stream();
        io_stream.write_all(&u32::MAX.to_be_bytes()).await.unwrap();
        assert!(server_result(task).await.is_err());
        assert_closed(&mut io_stream).await;
    }

    #[tokio::test]
    async fn wrong_protocol_string_closes_connection() {
        let a = side("alice");
        let b = side("bob");
        let (srv, _) = server_of(&b, fast());
        for proto in ["nestwork-link/2", "nestwork-link/1 ", "", "NESTWORK-LINK/1"] {
            let (c, task) = spawn_serve(&srv);
            let mut io = FrameIo::new(c, Duration::from_secs(5), Duration::from_secs(5));
            io.send(&ClientHello {
                protocol: proto.into(),
                nonce: vec![1; 32],
                key: a.id.public_key().to_bytes().to_vec(),
                endpoint_id: "ep".into(),
                name: "alice".into(),
            })
            .await
            .unwrap();
            let err = server_result(task).await.unwrap_err();
            assert!(err.to_string().contains("protocol"), "{proto:?}: {err}");
            let mut c = io.into_inner();
            assert_closed(&mut c).await;
        }
        assert!(b.store.load().await.unwrap().pending.is_empty());
    }

    #[tokio::test]
    async fn garbage_hello_closes_connection() {
        let b = side("bob");
        let (srv, _) = server_of(&b, fast());
        let (c, task) = spawn_serve(&srv);
        let mut io = FrameIo::new(c, Duration::from_secs(5), Duration::from_secs(5));
        io.send_frame(&[0xc1, 0xff, 0x00, 0x13]).await.unwrap();
        assert!(server_result(task).await.is_err());
    }

    #[tokio::test]
    async fn slow_loris_handshake_is_closed() {
        let b = side("bob");
        let cfg = LinkConfig {
            handshake_timeout: Duration::from_millis(200),
            ..fast()
        };
        let (srv, _) = server_of(&b, cfg);

        // No bytes at all.
        let (mut c, task) = spawn_serve(&srv);
        let started = tokio::time::Instant::now();
        let err = server_result(task).await.unwrap_err();
        assert!(matches!(err, NestError::Timeout { .. }), "{err}");
        assert!(started.elapsed() < Duration::from_secs(3));
        assert_closed(&mut c).await;

        // A few bytes, then silence.
        let (mut c, task) = spawn_serve(&srv);
        c.write_all(&[0, 0]).await.unwrap();
        assert!(matches!(
            server_result(task).await,
            Err(NestError::Timeout { .. })
        ));

        // Dribbling a 100-byte frame one byte every 50 ms never finishes in budget.
        let (mut c, task) = spawn_serve(&srv);
        let drip = tokio::spawn(async move {
            let mut bytes = 100u32.to_be_bytes().to_vec();
            bytes.extend([0x80u8; 100]);
            for b in bytes {
                if c.write_all(&[b]).await.is_err() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        assert!(matches!(
            server_result(task).await,
            Err(NestError::Timeout { .. })
        ));
        drip.abort();
    }

    #[tokio::test]
    async fn idle_after_handshake_is_closed() {
        let (a, b) = (side("alice"), side("bob"));
        b.approve(a.id.public_key(), "alice").await;
        let cfg = LinkConfig {
            read_timeout: Duration::from_millis(200),
            ..fast()
        };
        let (srv, _) = server_of(&b, cfg);
        let (client, task) = connect(&a, &b, &srv).await;
        let _client = client.unwrap();
        assert!(matches!(
            server_result(task).await,
            Err(NestError::Timeout { .. })
        ));
    }

    // ---------- client pinning ----------

    #[tokio::test]
    async fn changed_server_key_is_refused_by_client() {
        let a = side("alice");
        let b = side("bob");
        b.approve(a.id.public_key(), "alice").await;
        let (srv, _) = server_of(&b, fast());
        let (client, task) = connect(&a, &b, &srv).await;
        client.unwrap().close().await;
        server_result(task).await.unwrap();

        // Same endpoint id and name, new key (reinstall, or an impostor).
        let impostor = side("bob");
        impostor.approve(a.id.public_key(), "alice").await;
        let (srv2, _) = server_of(&impostor, fast());
        let (client, task) = connect(&a, &impostor, &srv2).await;
        match client {
            Err(NestError::EngineKeyMismatch {
                peer,
                expected,
                found,
                ..
            }) => {
                assert_eq!(peer, "bob");
                assert_eq!(expected, b.id.fingerprint());
                assert_eq!(found, impostor.id.fingerprint());
            }
            Err(e) => panic!("{e}"),
            Ok(_) => panic!("changed key accepted"),
        }
        // The client stopped before signing: the server never got an auth.
        let err = server_result(task).await.unwrap_err();
        assert!(!matches!(err, NestError::NotApproved { .. }), "{err}");
        // The pin was not replaced.
        let pinned = a.store.load().await.unwrap().pinned;
        assert_eq!(pinned.len(), 1);
        assert_eq!(pinned[0].key, b.id.public_key());
    }

    #[tokio::test]
    async fn server_claiming_other_endpoint_is_refused() {
        let (a, b) = (side("alice"), side("bob"));
        b.approve(a.id.public_key(), "alice").await;
        let (srv, _) = server_of(&b, fast());
        let (c, task) = spawn_serve(&srv);
        let target = DialTarget {
            endpoint_id: "ep-carol".into(),
            name: "carol".into(),
        };
        let err = LinkClient::connect(c, &a.id, &a.info, &target, &a.store, &fast())
            .await
            .err()
            .unwrap();
        assert!(err.to_string().contains("not the one dialed"), "{err}");
        assert!(server_result(task).await.is_err());
        assert!(a.store.load().await.unwrap().pinned.is_empty());
    }

    // ---------- RPC robustness ----------

    #[tokio::test]
    async fn unknown_rpc_gets_error_frame_and_connection_stays_usable() {
        let (a, b) = (side("alice"), side("bob"));
        b.approve(a.id.public_key(), "alice").await;
        let (srv, _) = server_of(&b, fast());
        let (client, task) = connect(&a, &b, &srv).await;
        let mut client = client.unwrap();

        #[derive(serde::Serialize)]
        struct Call {
            #[serde(rename = "type")]
            ty: &'static str,
            depth: u32,
        }
        #[derive(serde::Serialize)]
        struct Frame {
            id: u64,
            call: Call,
        }
        let body = encode(&Frame {
            id: 41,
            call: Call {
                ty: "OpenPortal",
                depth: 3,
            },
        })
        .unwrap();
        let reply = client.raw_call(&body).await.unwrap().unwrap();
        let reply: ResponseFrame = codec::decode(&reply).unwrap();
        assert_eq!(reply.id, 41);
        match reply.result {
            Response::Error(e) => assert_eq!(e.code, ErrorCode::UnknownRpc),
            other => panic!("{other:?}"),
        }

        // A known type with a bad body: BadRequest, still usable.
        #[derive(serde::Serialize)]
        struct BadPush {
            #[serde(rename = "type")]
            ty: &'static str,
            text: u32,
        }
        #[derive(serde::Serialize)]
        struct BadFrame {
            id: u64,
            call: BadPush,
        }
        let body = encode(&BadFrame {
            id: 42,
            call: BadPush {
                ty: "ClipboardPush",
                text: 5,
            },
        })
        .unwrap();
        let reply: ResponseFrame =
            codec::decode(&client.raw_call(&body).await.unwrap().unwrap()).unwrap();
        assert_eq!(reply.id, 42);
        assert!(matches!(
            reply.result,
            Response::Error(RpcError {
                code: ErrorCode::BadRequest,
                ..
            })
        ));

        client.ping().await.unwrap();
        client.close().await;
        server_result(task).await.unwrap();
    }

    #[tokio::test]
    async fn clipboard_push_over_256k_is_refused_and_connection_stays_usable() {
        let (a, b) = (side("alice"), side("bob"));
        b.approve(a.id.public_key(), "alice").await;
        let (srv, h) = server_of(&b, fast());
        let (client, task) = connect(&a, &b, &srv).await;
        let mut client = client.unwrap();
        let push = |n: usize| ClipboardPush {
            text: "x".repeat(n),
            origin: String::new(),
            seq: n as u64,
            manual: false,
        };
        client
            .clipboard_push(push(MAX_CLIPBOARD_TEXT))
            .await
            .unwrap();
        let err = client
            .clipboard_push(push(MAX_CLIPBOARD_TEXT + 1))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Refused"), "{err}");
        client.ping().await.unwrap();
        client.close().await;
        server_result(task).await.unwrap();
        let pushes = h.pushes.lock().unwrap();
        assert_eq!(pushes.len(), 1, "the handler never saw the oversize push");
        assert_eq!(pushes[0].1.text.len(), MAX_CLIPBOARD_TEXT);
    }

    // ---------- load ----------

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn pending_reconnect_loop_does_not_churn_disk_or_slow_approved_peers() {
        let (a, b, u) = (side("alice"), side("bob"), side("intruder"));
        b.approve(a.id.public_key(), "alice").await;
        let (srv, _) = server_of(&b, fast());
        let (client, task) = connect(&a, &b, &srv).await;
        let mut client = client.unwrap();
        let writes_before = b.store.write_count();

        // An unapproved key reconnects 50 times while the approved peer works.
        let (u, b) = (Arc::new(u), Arc::new(b));
        let hammer = {
            let (u, b, srv) = (u.clone(), b.clone(), srv.clone());
            tokio::spawn(async move {
                for _ in 0..50 {
                    let (res, t) = connect(&u, &b, &srv).await;
                    assert!(matches!(res, Err(NestError::NotApproved { .. })));
                    let _ = server_result(t).await;
                }
            })
        };
        let mut slowest = Duration::ZERO;
        for _ in 0..50 {
            let started = tokio::time::Instant::now();
            client.ping().await.unwrap();
            slowest = slowest.max(started.elapsed());
        }
        hammer.await.unwrap();

        let writes = b.store.write_count() - writes_before;
        assert!(writes <= 2, "50 reconnects caused {writes} writes");
        assert_eq!(b.store.load().await.unwrap().pending.len(), 1);
        assert!(slowest < Duration::from_secs(1), "slowest ping {slowest:?}");
        client.close().await;
        server_result(task).await.unwrap();
    }

    #[tokio::test]
    async fn stalled_handshakes_do_not_lock_out_connected_peers() {
        let (a, b, c) = (side("alice"), side("bob"), side("carol"));
        b.approve(a.id.public_key(), "alice").await;
        b.approve(c.id.public_key(), "carol").await;
        // First contact pins bob's key on the client: a file write with two
        // fsyncs, which can take longer than 500 ms on a loaded CI runner
        // (NW-29). Do it here, against a server with the normal budget, so
        // every handshake under the 500 ms budget below writes nothing.
        let (warm, _) = server_of(&b, fast());
        for s in [&a, &c] {
            let (res, t) = connect(s, &b, &warm).await;
            res.unwrap().close().await;
            server_result(t).await.unwrap();
        }
        let writes = || [&a, &b, &c].map(|s| s.store.write_count());
        let writes_before = writes();

        let cfg = LinkConfig {
            handshake_timeout: Duration::from_millis(500),
            max_connections: 32,
            max_handshakes: 8,
            ..fast()
        };
        let (srv, _) = server_of(&b, cfg);
        let (client, task) = connect(&a, &b, &srv).await;
        let mut alice = client.unwrap();

        // 8 connections that never speak fill the handshake slots …
        let stalled = stall_handshakes(&srv, 8).await;
        assert_eq!(srv.free_handshake_slots(), 0);
        // … the connected peer keeps working …
        alice.ping().await.unwrap();
        // … a new handshake is refused at once (not 24 free connection slots) …
        let (res, t) = connect(&c, &b, &srv).await;
        assert!(res.is_err());
        let err = server_result(t).await.unwrap_err();
        assert!(err.to_string().contains("handshakes"), "{err}");
        // … and once the stalled ones time out, new peers get in again.
        for (_conn, t) in stalled {
            assert!(matches!(
                server_result(t).await,
                Err(NestError::Timeout { .. })
            ));
        }
        // A timed-out connection gives its slot back before its task ends.
        assert_eq!(srv.free_handshake_slots(), 8);
        let (res, t) = connect(&c, &b, &srv).await;
        res.unwrap().close().await;
        server_result(t).await.unwrap();
        alice.ping().await.unwrap();
        alice.close().await;
        server_result(task).await.unwrap();
        // Nothing above touched the disk, so the 500 ms budget timed only
        // the handshake itself.
        assert_eq!(writes(), writes_before);
    }

    /// Outcome counts: [accepted, not approved, refused for capacity, timed out].
    async fn run_clients(
        b: &Arc<Side>,
        srv: &LinkServer<TestHandler>,
        clients: &[Arc<Side>],
        cfg: &LinkConfig,
    ) -> [usize; 4] {
        let tasks: Vec<_> = clients
            .iter()
            .map(|c| {
                let (c, b, srv, cfg) = (c.clone(), b.clone(), srv.clone(), cfg.clone());
                tokio::spawn(async move {
                    let (res, task) = connect_with(&c, &b, &srv, &cfg).await;
                    let out = match res {
                        Ok(mut cl) => {
                            cl.ping().await.unwrap();
                            cl.close().await;
                            0
                        }
                        Err(NestError::NotApproved { .. }) => 1,
                        Err(NestError::Timeout { .. }) => 3,
                        // Capacity refusal: the server closed before its hello.
                        Err(NestError::Protocol(_) | NestError::Io(_)) => 2,
                        Err(e) => panic!("unexpected client error: {e}"),
                    };
                    let srv_res = server_result(task).await;
                    if out == 2 {
                        let msg = srv_res.unwrap_err().to_string();
                        assert!(msg.contains("too many"), "{msg}");
                    }
                    out
                })
            })
            .collect();
        let all = async {
            let mut n = [0usize; 4];
            for t in tasks {
                n[t.await.unwrap()] += 1;
            }
            n
        };
        tokio::time::timeout(Duration::from_secs(120), all)
            .await
            .expect("deadlock: handshakes did not finish")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn hundred_concurrent_handshakes_complete_or_are_refused() {
        // Generous budget: this proves "no deadlock", not speed, on a loaded machine.
        let roomy = LinkConfig {
            handshake_timeout: Duration::from_secs(60),
            read_timeout: Duration::from_secs(60),
            write_timeout: Duration::from_secs(60),
            max_connections: 100,
            max_handshakes: 100,
        };
        let b = side("bob");
        let clients: Vec<Arc<Side>> = (0..100).map(|i| Arc::new(side(&format!("m{i}")))).collect();
        for c in &clients[..40] {
            b.approve(c.id.public_key(), &c.info.name).await;
        }
        let b = Arc::new(b);

        // Room for all: 40 approved get in, 60 unknown are refused, 50 of them
        // listed as pending (the cap), none time out.
        let (srv, _) = server_of(&b, roomy.clone());
        assert_eq!(
            run_clients(&b, &srv, &clients, &roomy).await,
            [40, 60, 0, 0]
        );
        assert_eq!(b.store.load().await.unwrap().pending.len(), PENDING_CAP);

        // Tight limit, all slots held by stalled connections: the other 96 are
        // refused at once, none time out or hang.
        let tight = LinkConfig {
            max_connections: 4,
            max_handshakes: 4,
            ..roomy.clone()
        };
        let (srv, _) = server_of(&b, tight.clone());
        let stalled = stall_handshakes(&srv, 4).await;
        assert_eq!(
            run_clients(&b, &srv, &clients[4..], &tight).await,
            [0, 0, 96, 0]
        );
        // Hanging up the stalled ones frees the slots; then a peer gets in.
        for (conn, t) in stalled {
            drop(conn);
            assert!(server_result(t).await.is_err());
        }
        assert_eq!(srv.free_handshake_slots(), 4);
        assert_eq!(
            run_clients(&b, &srv, &clients[..1], &tight).await,
            [1, 0, 0, 0]
        );
    }

    #[tokio::test]
    async fn admission_of_concurrent_unknowns_respects_cap() {
        let b = side("bob");
        let keys: Vec<PublicKey> = (0..PENDING_CAP + 10)
            .map(|_| Identity::generate().unwrap().public_key())
            .collect();
        let tasks: Vec<_> = keys
            .iter()
            .map(|k| {
                let s = b.store.clone();
                let claim = crate::approvals::PeerClaim {
                    key: *k,
                    name: "x".into(),
                    endpoint_id: "e".into(),
                };
                tokio::spawn(async move { s.admit(claim).await.unwrap() })
            })
            .collect();
        let mut full = 0;
        for t in tasks {
            if t.await.unwrap() == Admission::PendingFull {
                full += 1;
            }
        }
        assert_eq!(full, 10);
        assert_eq!(b.store.load().await.unwrap().pending.len(), PENDING_CAP);
    }
}
