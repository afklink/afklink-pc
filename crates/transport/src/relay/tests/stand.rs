//! A scripted relay on real loopback sockets, for the peer loop's tests: TCP on the PC's side, UDP
//! on the viewer's. The viewer is known to the PC by an address of a documentation range, because
//! the client asks for no private one.

use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

use tokio::net::{TcpListener, UdpSocket};

use super::*;

/// What the PC sees as the address of the viewer's `n`th socket.
pub(crate) fn seen_as(n: usize) -> SocketAddr {
    ([198, 51, 100, 7], 4000 + n as u16).into()
}

#[derive(Debug, Default, Clone)]
pub(crate) struct Happened {
    /// The PC connected, the last time.
    pub(crate) accepted: Option<std::time::Instant>,
    /// How many times it did.
    pub(crate) openings: usize,
    /// How its next connections are to fail, one each; the one after them is served.
    pub(crate) fails: VecDeque<Fails>,
    /// The PC gave the allocation back.
    pub(crate) farewell: bool,
    /// The connection is over, and since when.
    pub(crate) closed: Option<std::time::Instant>,
    /// The PC's datagrams in their order, by what they are; `None` for the allocation given back.
    pub(crate) from_pc: Vec<Option<Kind>>,
}

/// How the relay fails a try to open it.
#[derive(Debug, Clone)]
pub(crate) enum Fails {
    /// It takes the connection and never says a word.
    Silent,
    /// It hangs up at once, without a word.
    HangsUp,
    /// It asks for the credentials and hangs up.
    Answers,
}

pub(crate) struct Stand {
    pub(crate) port: u16,
    /// Where the viewer reaches the PC: the relayed address.
    pub(crate) relayed: SocketAddr,
    /// The allocation is granted from here on.
    grant: Arc<tokio::sync::Semaphore>,
    /// The viewer's sockets, by their real addresses.
    pub(crate) viewers: Arc<Mutex<Vec<SocketAddr>>>,
    /// Nothing passes from the viewer to the PC.
    pub(crate) deaf: Arc<AtomicBool>,
    /// Between the relay and the viewer, one way, in ms.
    pub(crate) delay_ms: Arc<std::sync::atomic::AtomicU64>,
    pub(crate) happened: Arc<Mutex<Happened>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Stand {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Stand {
    /// `viewer` is the real address of the viewer's first socket. An allocation waits for [`Self::grant`].
    pub(crate) async fn new(viewer: SocketAddr) -> Self {
        let listener = TcpListener::bind((HERE, 0)).await.unwrap();
        let udp = UdpSocket::bind((HERE, 0)).await.unwrap();
        let relayed = udp.local_addr().unwrap();
        let port = listener.local_addr().unwrap().port();
        let grant = Arc::new(tokio::sync::Semaphore::new(0));
        let deaf = Arc::<AtomicBool>::default();
        let happened = Arc::<Mutex<Happened>>::default();
        let viewers = Arc::new(Mutex::new(vec![viewer]));
        let delay_ms = Arc::<std::sync::atomic::AtomicU64>::default();
        let serving = serve(
            listener,
            udp,
            viewers.clone(),
            grant.clone(),
            deaf.clone(),
            delay_ms.clone(),
            happened.clone(),
        );
        Self {
            port,
            relayed,
            grant,
            viewers,
            deaf,
            delay_ms,
            happened,
            task: tokio::spawn(serving),
        }
    }

    pub(crate) fn grant(&self) {
        self.grant.add_permits(1);
    }

    /// The relay dies: its sockets are gone.
    pub(crate) fn die(&self) {
        self.task.abort();
    }

    pub(crate) fn happened(&self) -> Happened {
        self.happened.lock().unwrap().clone()
    }
}

async fn serve(
    listener: TcpListener,
    udp: UdpSocket,
    viewers: Arc<Mutex<Vec<SocketAddr>>>,
    grant: Arc<tokio::sync::Semaphore>,
    deaf: Arc<AtomicBool>,
    delay_ms: Arc<std::sync::atomic::AtomicU64>,
    happened: Arc<Mutex<Happened>>,
) {
    let udp = Arc::new(udp);
    let mut server = loop {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut server = Server::new(tcp);
        let fails = {
            let mut happened = happened.lock().unwrap();
            happened.accepted = Some(std::time::Instant::now());
            happened.openings += 1;
            happened.fails.pop_front()
        };
        match fails {
            None => break server,
            Some(Fails::HangsUp) => {}
            Some(Fails::Silent) => while server.incoming.next().await.is_ok() {},
            Some(Fails::Answers) => drop(server.challenge().await),
        }
    };
    let relayed = v4(udp.local_addr().unwrap());
    let opened = async {
        let asked = server.challenge().await;
        // The PC may leave while it waits.
        tokio::select! {
            permit = grant.acquire() => permit.unwrap().forget(),
            gone = server.incoming.next() => {
                assert!(gone.is_err(), "nothing is asked before the allocation");
                return false;
            }
        }
        server.allocated(&asked, relayed, 600).await;
        true
    };
    if opened.await {
        relay(&mut server, &udp, &viewers, &deaf, &delay_ms, &happened).await;
    }
    happened.lock().unwrap().closed = Some(std::time::Instant::now());
}

/// Both ways until the PC is gone.
async fn relay(
    server: &mut Server<tokio::net::TcpStream>,
    udp: &Arc<UdpSocket>,
    viewers: &Mutex<Vec<SocketAddr>>,
    deaf: &AtomicBool,
    delay_ms: &std::sync::atomic::AtomicU64,
    happened: &Mutex<Happened>,
) {
    let mut buf = vec![0; 2048];
    let mut channels = std::collections::HashMap::new();
    let mut coming: VecDeque<(Instant, SocketAddr, Vec<u8>)> = VecDeque::new();
    loop {
        let delay = Duration::from_millis(delay_ms.load(SeqCst));
        let next = coming.front().map(|(at, _, _)| *at);
        tokio::select! {
            () = sleep_until(next.unwrap_or_else(Instant::now)), if next.is_some() => {
                if let Some((_, from, data)) = coming.pop_front() {
                    server.data(from, &data).await;
                }
            }
            got = udp.recv_from(&mut buf) => {
                let Ok((n, from)) = got else { continue };
                let which = viewers.lock().unwrap().iter().position(|v| *v == from);
                if let Some(which) = which.filter(|_| !deaf.load(SeqCst)) {
                    coming.push_back((Instant::now() + delay, seen_as(which), buf[..n].to_vec()));
                }
            }
            frame = server.incoming.next() => {
                let Ok(raw) = frame.map(<[u8]>::to_vec) else { return };
                let seen = Seen { raw };
                let (to, data) = if seen.raw[0] >= 0x40 {
                    let len = usize::from(u16::from_be_bytes([seen.raw[2], seen.raw[3]]));
                    let to = channels.get(&seen.kind()).copied().expect("a bound channel");
                    (to, seen.raw[4..4 + len].to_vec())
                } else {
                    let m = seen.m();
                    match seen.kind() {
                        SEND_INDICATION => (m.peer.unwrap(), m.data.unwrap().to_vec()),
                        REFRESH => {
                            let life = m.lifetime.unwrap_or(600);
                            if life == 0 {
                                let mut happened = happened.lock().unwrap();
                                happened.farewell = true;
                                happened.from_pc.push(None);
                            }
                            server.grant(&seen, &[(LIFETIME, &life.to_be_bytes())]).await;
                            continue;
                        }
                        CHANNEL_BIND => {
                            // The number is the first attribute's value.
                            let number = u16::from_be_bytes([seen.raw[24], seen.raw[25]]);
                            channels.insert(number, m.peer.unwrap());
                            server.grant(&seen, &[]).await;
                            continue;
                        }
                        _ => {
                            server.grant(&seen, &[]).await;
                            continue;
                        }
                    }
                };
                happened.lock().unwrap().from_pc.push(Some(Kind::of(&data)));
                let all = viewers.lock().unwrap().clone();
                let real = (0..all.len()).find(|n| seen_as(*n) == to.into());
                if let Some(n) = real {
                    let (udp, to) = (udp.clone(), all[n]);
                    let going = async move {
                        tokio::time::sleep(delay).await;
                        let _ = udp.send_to(&data, to).await;
                    };
                    if delay.is_zero() {
                        going.await;
                    } else {
                        tokio::spawn(going);
                    }
                }
            }
        }
    }
}
