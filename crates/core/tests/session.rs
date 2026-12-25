use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::mpsc;
use twin_core::{host::{Ask, Host, Status}, proto::*, secure, store::Device, tunnel, viewer::{Event, Invite, Viewer}};

fn dir(n: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("twin-test-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

async fn until(h: &Host, what: &str, f: impl Fn(&Status) -> bool) -> Status {
    let mut rx = h.subscribe();
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let s = h.status();
            if f(&s) { return s }
            rx.changed().await.unwrap();
        }
    }).await.unwrap_or_else(|_| panic!("timed out: {what}: {:?}", h.status()))
}

async fn host(n: &str) -> Arc<Host> {
    let h = Host::new(tokio::runtime::Handle::current(), &dir(n), "PC", false, false, "boot 1").unwrap();
    h.set_encoders(vec![Codec::Hevc]);
    assert!(!h.status().enabled, "must start switched off");
    h.set_enabled(true);
    until(&h, "online", |s| s.online).await;
    h
}

async fn answer(h: &Host, ask: Ask, yes: bool) {
    let s = until(h, "prompt", |s| s.prompt.is_some()).await;
    let p = s.prompt.unwrap();
    assert_eq!(p.ask, ask);
    h.answer(p.id, yes);
}

async fn paired(n: &str) -> (Arc<Host>, Arc<Viewer>, Device) {
    let h = host(&format!("{n}-h")).await;
    let v = Viewer::new(&dir(&format!("{n}-v")), "Laptop", false).unwrap();
    h.start_pairing();
    let code = h.status().pairing_code.unwrap();
    let number = std::sync::Mutex::new(String::new());
    let compare = async {
        // Both screens show the same number before anything is accepted.
        while number.lock().unwrap().is_empty() || h.status().prompt.is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let n = number.lock().unwrap().clone();
        assert!(n.len() == 14 && h.status().prompt.unwrap().text.ends_with(&n));
        answer(&h, Ask::Pair, true).await
    };
    let (d, _) = tokio::join!(v.pair(&code, h.address(), |n| *number.lock().unwrap() = n), compare);
    (h, v, d.unwrap().remove(0))
}

struct Watch { tx: Option<mpsc::Sender<Msg>>, rx: mpsc::UnboundedReceiver<Event> }
impl Watch {
    fn start(h: &Host, v: &Arc<Viewer>, d: &Device) -> Self { Self::say(h, v, d, "") }
    fn say(h: &Host, v: &Arc<Viewer>, d: &Device, message: &str) -> Self {
        let message = message.to_string();
        let (tx, out) = mpsc::channel(64);
        let (etx, rx) = mpsc::unbounded_channel();
        let (v, d, at) = (v.clone(), d.clone(), h.address());
        tokio::spawn(async move { v.watch(&d, vec![Codec::Hevc, Codec::Av1], true, message, at, out, |e| { let _ = etx.send(e); }).await });
        Self { tx: Some(tx), rx }
    }
    async fn next(&mut self) -> Event {
        tokio::time::timeout(Duration::from_secs(20), self.rx.recv()).await.expect("event").expect("open")
    }
    async fn send(&self, m: Msg) { self.tx.as_ref().unwrap().send(m).await.unwrap() }
    async fn ended(&mut self) -> String {
        loop { if let Event::Ended(r) = self.next().await { return r } }
    }
}
fn frame(key: bool, n: u8) -> Frame { Frame { key, codec: Codec::Hevc, width: 4, height: 2, data: vec![n; 100_000] } }
fn click() -> Msg { Msg::Input { e: InputEvent::Button { x: 1, y: 2, button: 0, down: true } } }
fn input(h: &Host) -> Option<InputEvent> { h.next_input(Duration::from_millis(400)) }

fn cloudflare(v: &Viewer) {
    v.set_cloudflare(&tokio::runtime::Handle::current(), true, || {}).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn full_session() {
    let (h, v, d) = paired("full").await;
    full(h, v, d, false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn full_session_through_a_tunnel() {
    let (h, v, d) = paired("tun").await;
    cloudflare(&v);
    full(h, v, d, true).await;
}

/// Asks to continue in a tunnel where `who` answers, and returns the host's first reply.
async fn continue_with(h: &Host, viewer: &str, who: &[u8]) -> (Msg, bool) {
    let store = twin_core::store::Store::open(&std::env::temp_dir().join(format!("twin-test-{}-{viewer}", std::process::id()))).unwrap();
    let t = tunnel::Tunnel::start(&tokio::runtime::Handle::current(), &std::env::temp_dir(), false, || {}).unwrap();
    let e = t.expect().await.unwrap();
    let ep = secure::endpoint(store.route_key().unwrap(), false, false).await.unwrap();
    let conn = ep.connect(h.address().unwrap(), secure::ALPN).await.unwrap();
    let mut tls = secure::dial(&conn, &store.identity_key().unwrap()).await.unwrap();
    write_msg(&mut tls, &Msg::Hello { version: VERSION, name: "x".into() }).await.unwrap();
    write_msg(&mut tls, &Msg::Connect { codecs: vec![], relay: Some(e.relay.clone()), message: String::new(), audio: false, intro: None, extras: false }).await.unwrap();
    // Reached the end of the handshake, so it was refused because of who answered.
    let s = secure::dial_over(e.arrive().await.unwrap(), who).await;
    answer(h, Ask::View, true).await;
    (read_msg(&mut tls).await.unwrap(), s.is_ok())
}

#[tokio::test(flavor = "multi_thread")]
async fn someone_else_in_the_tunnel_is_refused() {
    let (h, _v, _d) = paired("else").await;
    let stranger = secure::generate_identity().unwrap();
    let (reply, handshake) = continue_with(&h, "else-v", &stranger).await;
    assert!(handshake && matches!(reply, Msg::Accepted { .. }), "{reply:?}");
    let (h, _v, _d) = paired("same").await;
    let own = twin_core::store::Store::open(&std::env::temp_dir().join(format!("twin-test-{}-same-v", std::process::id()))).unwrap().identity_key().unwrap();
    assert_eq!(continue_with(&h, "same-v", &own).await.0, Msg::Switch);
}

#[tokio::test(flavor = "multi_thread")]
async fn tunnel_disconnects_and_declines() {
    let (h, v, d) = paired("tleave").await;
    cloudflare(&v);
    let mut w = Watch::start(&h, &v, &d);
    answer(&h, Ask::View, true).await;
    assert!(matches!(w.next().await, Event::Accepted { cloudflare: true, .. }));
    w.send(Msg::RequestControl { message: String::new() }).await;
    until(&h, "prompt", |s| s.prompt.is_some()).await;
    // Switching it off only counts for later sessions.
    v.set_cloudflare(&tokio::runtime::Handle::current(), false, || {}).unwrap();
    let id = h.status().live.unwrap().id;
    assert!(h.push_frame(id, frame(true, 1)));
    assert!(matches!(w.next().await, Event::Video(_)));
    w.tx = None;
    let s = until(&h, "gone", |s| s.live.is_none()).await;
    assert!(s.prompt.is_none(), "stale control prompt left behind");
    cloudflare(&v);
    let mut w = Watch::start(&h, &v, &d);
    answer(&h, Ask::View, false).await;
    assert_eq!(w.ended().await, "The request was declined");
}

async fn full(h: Arc<Host>, v: Arc<Viewer>, d: Device, tunneled: bool) {
    let mut w = Watch::start(&h, &v, &d);
    let s = until(&h, "view prompt", |s| s.prompt.is_some()).await;
    assert!(s.live.is_none(), "nothing may be live before consent");
    answer(&h, Ask::View, true).await;
    assert!(matches!(w.next().await, Event::Accepted { cloudflare, .. } if cloudflare == tunneled));
    let id = until(&h, "live", |s| s.live.is_some()).await.live.unwrap().id;

    // Video; frames before the first keyframe are withheld.
    assert!(h.push_frame(id, frame(false, 0)));
    let p = h.plan(id, Duration::ZERO).unwrap();
    assert!(p.ready && p.key && p.codec == Codec::Hevc, "{p:?}");
    assert!(h.push_frame(id, frame(true, 1)));
    let Event::Video(f) = w.next().await else { panic!() };
    assert_eq!(f, frame(true, 1));
    w.send(Msg::Ack).await;

    // Codec fallback.
    w.send(Msg::CodecFailed { codec: Codec::Hevc }).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let p = h.plan(id, Duration::ZERO).unwrap();
    assert!(p.key && p.codec == Codec::H264);
    assert!(!h.codec_failed(id, Codec::H264));
    let frame = |key, n| Frame { codec: Codec::H264, ..frame(key, n) };

    // Input without control is ignored, even a forged ReleaseAll.
    w.send(click()).await;
    w.send(Msg::Input { e: InputEvent::ReleaseAll }).await;
    assert_eq!(input(&h), None);

    w.send(Msg::RequestControl { message: String::new() }).await;
    answer(&h, Ask::Control, true).await;
    assert!(matches!(w.next().await, Event::Control(true)));
    w.send(click()).await;
    assert!(matches!(input(&h), Some(InputEvent::Button { .. })));

    // Queued input dies with the permission.
    w.send(click()).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    h.revoke_control();
    assert_eq!(input(&h), Some(InputEvent::ReleaseAll));
    assert_eq!(input(&h), None);
    assert!(matches!(w.next().await, Event::Control(false)));

    // Paused: no frames, and a fresh keyframe is needed afterwards.
    h.set_paused(true);
    assert!(matches!(w.next().await, Event::Paused(true)));
    assert!(h.push_frame(id, frame(true, 2)));
    assert!(!h.plan(id, Duration::ZERO).unwrap().ready);
    h.set_paused(false);
    assert!(matches!(w.next().await, Event::Paused(false)), "no video may arrive while paused");
    assert!(h.push_frame(id, frame(false, 3)));
    assert!(h.push_frame(id, frame(true, 4)));
    let Event::Video(f) = w.next().await else { panic!() };
    assert_eq!(f.data[0], 4);

    h.stop();
    assert!(!h.push_frame(id, frame(true, 5)));
    assert_eq!(w.ended().await, "You stopped sharing");
    assert!(h.status().enabled);
}

#[tokio::test(flavor = "multi_thread")]
async fn declining_and_cooldown() {
    let (h, v, d) = paired("deny").await;
    let mut w = Watch::start(&h, &v, &d);
    answer(&h, Ask::View, false).await;
    assert_eq!(w.ended().await, "The request was declined");
    let mut w = Watch::start(&h, &v, &d);
    assert!(w.ended().await.contains("Wait"));
    assert!(h.status().prompt.is_none() && h.status().live.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn strangers_and_bad_codes() {
    let (h, _v, d) = paired("bad").await;
    // Knows the host's address and key, but is not paired: no prompt at all.
    let x = Viewer::new(&dir("bad-x"), "Stranger", false).unwrap();
    let mut w = Watch::start(&h, &x, &d);
    assert_eq!(w.ended().await, "This device is not paired");
    // Wrong secret, then reuse of a spent code.
    h.start_pairing();
    let good = h.status().pairing_code.unwrap();
    let mut b = good.clone().into_bytes();
    let i = 80;
    b[i] = if b[i] == b'A' { b'B' } else { b'A' };
    let bad = String::from_utf8(b).unwrap();
    assert!(x.pair(&bad, h.address(), |_| {}).await.unwrap_err().to_string().contains("wrong"));
    let (r, _) = tokio::join!(x.pair(&good, h.address(), |_| {}), answer(&h, Ask::Pair, false));
    assert_eq!(r.unwrap_err().to_string(), "Pairing was declined");
    assert!(x.pair(&good, h.address(), |_| {}).await.unwrap_err().to_string().contains("wrong"));
    assert_eq!(h.status().devices.len(), 1);
}

/// `v` adds `x`, both by the book.
async fn introduce(v: &Arc<Viewer>, at: iroh::EndpointAddr, x: &Viewer, yes: bool) -> (anyhow::Result<String>, anyhow::Result<Vec<Device>>) {
    let (show, mut shown) = mpsc::unbounded_channel();
    let (tx, answer) = tokio::sync::oneshot::channel();
    let v = v.clone();
    let inviting = tokio::spawn(async move { v.invite(|i| { let _ = show.send(i); }, answer).await });
    let Some(Invite::Code(code)) = shown.recv().await else { panic!("no code") };
    // Somebody without the code does not get in the way.
    let wrong = secure::PairCode::new(secure::PairCode::decode(&code).unwrap().address).unwrap().encode();
    assert!(x.pair(&wrong, Some(at.clone()), |_| panic!("compared")).await.unwrap_err().to_string().contains("wrong"));
    let number = std::sync::Mutex::new(String::new());
    let person = async {
        let Some(Invite::Compare { name, number: n }) = shown.recv().await else { panic!("no number") };
        assert_eq!(name, "Phone");
        while number.lock().unwrap().is_empty() { tokio::time::sleep(Duration::from_millis(5)).await }
        assert_eq!(*number.lock().unwrap(), n);
        tx.send(yes).unwrap();
    };
    let (got, _) = tokio::join!(x.pair(&code, Some(at.clone()), |n| *number.lock().unwrap() = n), person);
    let invited = inviting.await.unwrap();
    // Closed again.
    assert!(!matches!(tokio::time::timeout(Duration::from_secs(1), x.pair(&code, Some(at), |_| {})).await, Ok(Ok(_))));
    (invited, got)
}

#[tokio::test(flavor = "multi_thread")]
async fn introducing_another_viewer() {
    let (h, v, d) = paired("intro").await;
    let x = Viewer::new(&dir("intro-x"), "Phone", false).unwrap();
    let at = v.address().await.unwrap();
    let (a, b) = introduce(&v, at.clone(), &x, false).await;
    assert!(a.is_err() && b.unwrap_err().to_string().contains("declined") && x.devices().is_empty());
    let (a, b) = introduce(&v, at.clone(), &x, true).await;
    assert_eq!(a.unwrap(), "Phone");
    let mut to = b.unwrap();
    let new = to.remove(0);
    assert!(to.is_empty() && new.key == d.key && new.name == "PC" && new.intro.is_some());
    // Not known there yet, so it cannot pass anything on.
    let (_tx, rx) = tokio::sync::oneshot::channel();
    assert!(x.invite(|_| {}, rx).await.is_err());
    // Its word is for nobody else.
    let thief = Viewer::new(&dir("intro-t"), "Phone", false).unwrap();
    assert_eq!(Watch::start(&h, &thief, &new).ended().await, "This device is not paired");

    // Asks once, even if requests are accepted automatically. The message cannot replace that question.
    h.set_auto_accept(true);
    let mut w = Watch::say(&h, &x, &new, "hello");
    let p = until(&h, "prompt", |s| s.prompt.is_some()).await.prompt.unwrap();
    assert!(p.ask == Ask::Pair && p.text.contains("\"Phone\" was added by \"Laptop\"") && !p.text.contains("hello"));
    h.answer(p.id, true);
    assert!(matches!(w.next().await, Event::Accepted { .. }));
    drop(w);
    until(&h, "left", |s| s.live.is_none()).await;
    assert_eq!(h.status().devices.len(), 2);
    assert!(x.devices()[0].intro.is_none(), "not needed any more");
    let mut w = Watch::start(&h, &x, &x.devices()[0]);
    assert!(matches!(w.next().await, Event::Accepted { .. }));
    // Removed is removed, whatever was signed before. The other one is not affected.
    h.remove_device(&h.status().devices.iter().find(|d| d.name == "Phone").unwrap().key);
    w.ended().await;
    assert_eq!(Watch::start(&h, &x, &new).ended().await, "This device is not paired");
    h.set_auto_accept(true);
    assert!(matches!(Watch::start(&h, &v, &d).next().await, Event::Accepted { .. }));
}

/// Whether another viewer finds this one with nothing but the code.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the internet"]
async fn introducing_over_the_internet() {
    drop(paired("net").await);
    let v = Viewer::new(&std::env::temp_dir().join(format!("twin-test-{}-net-v", std::process::id())), "Laptop", true).unwrap();
    let x = Viewer::new(&dir("net-x"), "Phone", true).unwrap();
    let (show, mut shown) = mpsc::unbounded_channel();
    let (tx, answer) = tokio::sync::oneshot::channel();
    tx.send(true).unwrap();
    let inviting = tokio::spawn(async move { v.invite(|i| { let _ = show.send(i); }, answer).await });
    let Some(Invite::Code(code)) = shown.recv().await else { panic!("no code") };
    tokio::time::sleep(Duration::from_secs(5)).await; // nobody types faster
    assert_eq!(x.pair(&code, None, |_| {}).await.unwrap().len(), 1);
    assert_eq!(inviting.await.unwrap().unwrap(), "Phone");
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_paired_viewer_can_introduce() {
    let (h, v, d) = paired("vouch").await;
    let x = Viewer::new(&dir("vouch-x"), "Phone", false).unwrap();
    let at = v.address().await.unwrap();
    let new = introduce(&v, at, &x, true).await.1.unwrap().remove(0);
    // A no is a no.
    let mut w = Watch::start(&h, &x, &new);
    answer(&h, Ask::Pair, false).await;
    assert_eq!(w.ended().await, "Pairing was declined");
    assert_eq!(h.status().devices.len(), 1);
    h.remove_device(&h.status().devices[0].key);
    assert_eq!(Watch::start(&h, &x, &new).ended().await, "This device is not paired");
    assert_eq!(Watch::start(&h, &v, &d).ended().await, "This device is not paired");
}

#[tokio::test(flavor = "multi_thread")]
async fn impostor_host_is_rejected() {
    let (_h, v, d) = paired("imp").await;
    let other = host("imp-other").await;
    let mut w = Watch::start(&other, &v, &d);
    assert!(w.ended().await.contains("not the device you paired with"));
    assert!(other.status().prompt.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn switches() {
    let (h, v, d) = paired("sw").await;
    let mut w = Watch::start(&h, &v, &d);
    answer(&h, Ask::View, true).await;
    w.next().await;
    // Control disabled: refused without bothering anyone.
    h.set_allow_control(false);
    w.send(Msg::RequestControl { message: String::new() }).await;
    assert!(matches!(w.next().await, Event::ControlDenied));
    assert!(h.status().prompt.is_none());
    // Removing the device ends its session.
    h.remove_device(&d_key(&h));
    assert_eq!(w.ended().await, "This device was removed");
    // Main switch.
    h.set_enabled(false);
    let s = h.status();
    assert!(!s.enabled && !s.online && s.live.is_none() && h.address().is_none());
}
fn d_key(h: &Host) -> String { h.status().devices[0].key.clone() }

#[tokio::test(flavor = "multi_thread")]
async fn viewer_leaving_cleans_up() {
    let (h, v, d) = paired("leave").await;
    let mut w = Watch::start(&h, &v, &d);
    answer(&h, Ask::View, true).await;
    w.next().await;
    w.send(Msg::RequestControl { message: String::new() }).await;
    until(&h, "prompt", |s| s.prompt.is_some()).await;
    w.tx = None;
    let s = until(&h, "gone", |s| s.live.is_none()).await;
    assert!(s.prompt.is_none(), "stale control prompt left behind");
}

#[tokio::test(flavor = "multi_thread")]
async fn typed_messages() {
    let (h, v, d) = paired("msg").await;
    // Cannot fake the layout, hide or reorder anything, or push the rest out of view.
    let mut w = Watch::say(&h, &v, &d, &format!(" Can I\n\nhelp\u{202e} you?{}", "!".repeat(500)));
    let p = until(&h, "prompt", |s| s.prompt.is_some()).await.prompt.unwrap();
    assert_eq!(p.title, "Share your screen and sound?");
    let text = p.text.strip_prefix("\"Laptop\" says: ").unwrap();
    assert!(text.starts_with("Can I help you?!") && text.chars().count() == twin_core::MESSAGE_LIMIT, "{text}");
    h.answer(p.id, true);
    w.next().await;
    w.send(Msg::RequestControl { message: "Let me click it".into() }).await;
    let p = until(&h, "prompt", |s| s.prompt.is_some()).await.prompt.unwrap();
    assert_eq!((p.title.as_str(), p.text.as_str()), ("Allow control?", "\"Laptop\" says: Let me click it"));
    h.answer(p.id, true);
    assert!(matches!(w.next().await, Event::Control(true)));
    h.revoke_control();
    assert!(matches!(w.next().await, Event::Control(false)));
    // Nothing visible typed: the usual sentence.
    w.send(Msg::RequestControl { message: " \u{200b} ".into() }).await;
    let p = until(&h, "prompt", |s| s.prompt.is_some()).await.prompt.unwrap();
    assert!(p.text.contains("wants to use this device"), "{}", p.text);
}

#[test]
fn messages_work_with_older_versions() {
    #[derive(serde::Deserialize, Debug, PartialEq)]
    #[serde(tag = "t", rename_all = "snake_case")]
    enum Old { RequestControl }
    let new = serde_json::to_string(&Msg::RequestControl { message: "hi".into() }).unwrap();
    assert_eq!(serde_json::from_str::<Old>(&new).unwrap(), Old::RequestControl);
    let old = serde_json::from_str::<Msg>(r#"{"t":"request_control"}"#).unwrap();
    assert_eq!(old, Msg::RequestControl { message: String::new() });
}

#[tokio::test(flavor = "multi_thread")]
async fn alias() {
    let (h, v, d) = paired("alias").await;
    // The name from pairing stays visible, and the brackets around it cannot be imitated.
    v.set_alias("Neko (PC)").unwrap();
    let mut w = Watch::say(&h, &v, &d, "hi");
    let p = until(&h, "prompt", |s| s.prompt.is_some()).await.prompt.unwrap();
    assert_eq!(p.text, "\"Neko PC (Laptop)\" says: hi");
    h.answer(p.id, true);
    w.next().await;
    assert_eq!(until(&h, "live", |s| s.live.is_some()).await.live.unwrap().peer, "Neko PC (Laptop)");
    w.tx = None;
    until(&h, "gone", |s| s.live.is_none()).await;
    // Remembered; empty goes back to the computer's name.
    let saved = |n: &str| twin_core::store::Store::open(&std::env::temp_dir().join(format!("twin-test-{}-{n}", std::process::id()))).unwrap().alias().to_string();
    assert_eq!(saved("alias-v"), "Neko PC");
    v.set_alias("  ").unwrap();
    assert_eq!(saved("alias-v"), "");
    let _w = Watch::start(&h, &v, &d);
    let p = until(&h, "prompt", |s| s.prompt.is_some()).await.prompt.unwrap();
    assert!(p.text.starts_with("\"Laptop\" wants"), "{}", p.text);
}

#[tokio::test(flavor = "multi_thread")]
async fn sound() {
    let (h, v, d) = paired("sound").await;
    let mut w = Watch::start(&h, &v, &d);
    let p = until(&h, "prompt", |s| s.prompt.is_some()).await.prompt.unwrap();
    assert!(p.title.contains("sound") && p.text.contains("hear"));
    h.answer(p.id, true);
    w.next().await;
    let l = until(&h, "live", |s| s.live.is_some()).await.live.unwrap();
    assert!(l.sound && h.wants_sound(l.id) && !h.wants_sound(l.id + 1));
    let noise: Vec<i16> = (0..9600).map(|i| ((i * 7919) % 20000 - 10000) as i16).collect();
    assert!(h.push_sound(l.id, &noise));
    for _ in 0..5 {
        let Event::Sound(s) = w.next().await else { panic!() };
        assert_eq!(s.len(), 1920);
    }
    // Neither a pause nor the switch lets anything through.
    h.set_paused(true);
    assert!(!h.push_sound(l.id, &noise));
    assert!(matches!(w.next().await, Event::Paused(true)));
    h.set_paused(false);
    assert!(matches!(w.next().await, Event::Paused(false)));
    h.set_share_sound(false);
    assert!(!h.push_sound(l.id, &noise) && !h.status().live.unwrap().sound);
    w.tx = None;
    until(&h, "gone", |s| s.live.is_none()).await;
    let _w = Watch::start(&h, &v, &d);
    let p = until(&h, "prompt", |s| s.prompt.is_some()).await.prompt.unwrap();
    assert!(!p.title.contains("sound") && !p.text.contains("hear"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_person_at_the_device_wins() {
    let (h, v, d) = paired("local").await;
    let mut w = Watch::start(&h, &v, &d);
    answer(&h, Ask::View, true).await;
    w.next().await;
    h.local_input();
    assert_eq!(input(&h), None, "nothing to let go without control");
    w.send(Msg::RequestControl { message: String::new() }).await;
    answer(&h, Ask::Control, true).await;
    assert!(matches!(w.next().await, Event::Control(true)));
    w.send(click()).await;
    assert!(matches!(input(&h), Some(InputEvent::Button { .. })));
    h.local_input();
    assert_eq!(input(&h), Some(InputEvent::ReleaseAll));
    w.send(click()).await;
    assert_eq!(input(&h), None);
    tokio::time::sleep(Duration::from_millis(600)).await;
    w.send(click()).await;
    assert!(matches!(input(&h), Some(InputEvent::Button { .. })));
}

#[tokio::test(flavor = "multi_thread")]
async fn accepting_automatically() {
    let (h, v, d) = paired("auto").await;
    h.set_auto_accept(true);
    let s = h.status();
    assert!(s.auto_accept && s.auto_accept_restarts == 1);
    let mut w = Watch::start(&h, &v, &d);
    assert!(matches!(w.next().await, Event::Accepted { .. }));
    w.send(Msg::RequestControl { message: String::new() }).await;
    assert!(matches!(w.next().await, Event::Control(true)));
    // The viewer letting go is no reason to stop.
    w.send(Msg::ReleaseControl).await;
    assert!(matches!(w.next().await, Event::Control(false)));
    assert!(h.status().auto_accept);
    // Without the permission it needs, control has to be asked for.
    h.set_can_control(false);
    w.send(Msg::RequestControl { message: String::new() }).await;
    answer(&h, Ask::Control, false).await;
    assert!(matches!(w.next().await, Event::ControlDenied));
    // Stopping is, or the viewer would be back a moment later.
    h.stop();
    w.ended().await;
    assert!(!h.status().auto_accept);
    let _w = Watch::start(&h, &v, &d);
    answer(&h, Ask::View, false).await;
    // Strangers still cannot get in, and pairing still asks.
    h.set_auto_accept(true);
    let x = Viewer::new(&dir("auto-x"), "Stranger", false).unwrap();
    assert_eq!(Watch::start(&h, &x, &d).ended().await, "This device is not paired");
    h.start_pairing();
    let code = h.status().pairing_code.unwrap();
    let (r, _) = tokio::join!(x.pair(&code, h.address(), |_| {}), answer(&h, Ask::Pair, false));
    assert!(r.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn accepting_automatically_survives_one_restart() {
    let d = dir("restart");
    let start = |boot: &str| Host::new(tokio::runtime::Handle::current(), &d, "PC", false, false, boot).unwrap();
    start("a").set_auto_accept(true);
    // Opening the app again is not a restart.
    let s = start("a").status();
    assert!(s.auto_accept && s.auto_accept_restarts == 1);
    for _ in 0..2 {
        let s = start("b").status();
        assert!(s.auto_accept && s.auto_accept_restarts == 0);
    }
    assert!(!start("c").status().auto_accept);
    assert!(!start("b").status().auto_accept);
    // If restarts cannot be counted, it stays off.
    start("a").set_auto_accept(true);
    assert!(!start("").status().auto_accept);
    let h = start("");
    h.set_auto_accept(true);
    assert!(!h.status().auto_accept);
}

#[tokio::test(flavor = "multi_thread")]
async fn microphone_camera_and_commands() {
    use Extra::*;
    let (h, v, d) = paired("extra").await;
    h.set_extras(&Extra::ALL);
    let ask = |what| Msg::Request { what, message: String::new() };
    let mut w = Watch::start(&h, &v, &d);
    answer(&h, Ask::View, true).await;
    assert!(matches!(w.next().await, Event::Accepted { offers, .. } if offers.is_empty()), "off unless switched on");
    let id = h.status().live.unwrap().id;
    for what in Extra::ALL {
        w.send(ask(what)).await;
        assert!(matches!(w.next().await, Event::ExtraDenied(x) if x == what));
    }
    assert!(h.status().prompt.is_none());
    // Nothing without permission, whatever the viewer sends or the capture code hands over.
    w.send(Msg::Run { id: 1, command: "echo no".into() }).await;
    assert!(matches!(w.next().await, Event::Exit { id: 1, code: None, .. }));
    let noise: Vec<i16> = (0..9600).map(|n| (n * 7919 % 20011 - 10000) as i16).collect();
    assert!(!h.push_microphone(id, &noise) && !h.push_camera(id, vec![1]) && !h.camera_ready(id));

    for (n, (what, a)) in [(Microphone, Ask::Microphone), (Camera, Ask::Camera), (Shell, Ask::Shell)].into_iter().enumerate() {
        h.allow_extra(what, true);
        assert!(matches!(w.next().await, Event::Offers(o) if o.len() == n + 1));
        w.send(ask(what)).await;
        answer(&h, a, true).await;
        assert!(matches!(w.next().await, Event::Extra(x, true) if x == what));
    }
    assert_eq!(h.status().live.unwrap().uses, "microphone, camera and commands");
    assert!(h.push_microphone(id, &noise));
    assert!(matches!(w.next().await, Event::Microphone(p) if p.len() == 1920));
    assert!(h.camera_ready(id) && h.push_camera(id, vec![7; 50_000]) && !h.camera_ready(id));
    loop { match w.next().await { Event::Microphone(_) => {}, Event::Camera(j) => break assert_eq!(j.len(), 50_000), e => panic!("{e:?}") } }
    until(&h, "camera", |_| true).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(h.camera_ready(id), "answered");

    #[cfg(unix)]
    {
        let mut run = async |id, command: &str| {
            w.send(Msg::Run { id, command: command.into() }).await;
            let mut all = String::new();
            loop { match w.next().await {
                Event::Output { id: i, text } if i == id => all += &text,
                Event::Exit { id: i, code, dir } if i == id => return (all, code, dir),
                Event::Microphone(_) => {}
                e => panic!("{e:?}"),
            } }
        };
        assert_eq!(run(2, "cd /usr; echo hello; exit 4").await, ("hello\n".into(), Some(4), "/usr".into()));
        assert_eq!(run(3, "pwd").await.0, "/usr\n");
        assert!(run(4, "head -c 300000 /dev/zero | tr '\\0' x").await.0.len() == 300_000);
        assert!(h.status().live.unwrap().command.starts_with("head"));
        // Stopped by the viewer, then by the person there.
        w.send(Msg::Run { id: 5, command: "sleep 30".into() }).await;
        w.send(Msg::StopRun).await;
        assert!(matches!(w.next().await, Event::Exit { id: 5, code: None, .. }));
        w.send(Msg::Run { id: 6, command: "sleep 30".into() }).await;
        until(&h, "running", |s| s.live.as_ref().unwrap().command.starts_with("sleep")).await;
    }
    h.set_auto_accept(true);
    h.revoke(Shell);
    assert!(!h.status().auto_accept, "like taking back control");
    let mut left = vec!["exit", "off"];
    while !left.is_empty() { match w.next().await {
        Event::Exit { id: 6, code: None, .. } => left.retain(|l| *l != "exit"),
        Event::Extra(Shell, false) => { left.retain(|l| *l != "off"); if cfg!(not(unix)) { break } }
        e => panic!("{e:?}"),
    } }
    // Paused: nothing leaves, but it stays allowed.
    h.set_paused(true);
    assert!(matches!(w.next().await, Event::Paused(true)));
    assert!(!h.push_microphone(id, &noise) && !h.push_camera(id, vec![1]));
    h.set_paused(false);
    assert!(h.wants(id, Microphone));
    // A no, and accepting automatically.
    assert!(matches!(w.next().await, Event::Paused(false)));
    h.set_auto_accept(true);
    w.send(ask(Shell)).await;
    assert!(matches!(w.next().await, Event::Extra(Shell, true)));
    h.revoke_all();
    assert!(h.status().live.unwrap().extras.is_empty());
    for _ in 0..3 { assert!(matches!(w.next().await, Event::Extra(_, false))); }
    w.send(ask(Camera)).await;
    answer(&h, Ask::Camera, false).await;
    assert!(matches!(w.next().await, Event::ExtraDenied(Camera)));
}
