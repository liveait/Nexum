//! Owned offline, explicit-peer and opt-in UDP tracker metadata inspections.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use nexum_core::nexum_resolver::torrent::{self, MetainfoError, MetainfoSummary};
use nexum_core::nexum_resolver::{
    magnet::{self, MagnetInfo},
    torrent::{
        metadata::{self, MetadataError},
        tracker_selection::{self, EndpointPolicy, SelectedTracker},
        udp_tracker,
    },
};
use nexum_protocol::RpcErrorObject;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const MAX_ACTIVE: usize = 2;
const MAX_RECORDS: usize = 16;
const PARSE_BUDGET: Duration = Duration::from_secs(5);
const RESULT_TTL: Duration = Duration::from_secs(600);
const REAP_INTERVAL: Duration = Duration::from_millis(10);
const TRACKER_TIMEOUT: Duration = Duration::from_secs(20);
const TRACKER_PEER_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_ENCODED: usize = torrent::MAX_METAINFO_BYTES.div_ceil(3) * 4;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Principal {
    Anonymous,
    Authenticated,
}

struct Inspected {
    _raw: Vec<u8>,
    summary: MetainfoSummary,
}
type Parse =
    dyn Fn(&[u8], &AtomicBool, Instant) -> Result<MetainfoSummary, MetainfoError> + Send + Sync;
type Worker = JoinHandle<Result<Inspected, &'static str>>;

enum Source {
    Metainfo(String),
    Magnet(MagnetInfo, std::net::SocketAddr),
    Tracker(SelectedTracker, EndpointPolicy),
}

struct Job {
    principal: Principal,
    expires: Instant,
    cancel: Arc<AtomicBool>,
    worker: Option<Worker>,
    joining: bool,
    phase: &'static str,
    error: Option<&'static str>,
    result: Option<Inspected>,
}
#[derive(Default)]
struct Registry {
    stopped: bool,
    jobs: HashMap<String, Job>,
}
struct Inner {
    registry: Mutex<Registry>,
    wake: Condvar,
}

pub(super) struct Inspector {
    inner: Arc<Inner>,
    reaper: Mutex<Option<JoinHandle<()>>>,
    parse: Arc<Parse>,
    ttl: Duration,
    parse_budget: Duration,
    tracker_policy: Option<EndpointPolicy>,
}

pub(super) struct ShutdownGuard(Arc<Inspector>);
impl Drop for ShutdownGuard {
    fn drop(&mut self) {
        self.0.shutdown();
    }
}

fn not_found() -> RpcErrorObject {
    RpcErrorObject {
        code: -32031,
        message: "inspection not found or expired".into(),
        data: None,
    }
}
fn exhausted() -> RpcErrorObject {
    RpcErrorObject {
        code: -32030,
        message: "inspection resource limit reached".into(),
        data: None,
    }
}

impl Inspector {
    pub(super) fn new() -> io::Result<Self> {
        Self::with_tracker_policy(None)
    }

    pub(super) fn with_tracker_policy(policy: Option<EndpointPolicy>) -> io::Result<Self> {
        let mut inspector = Self::with_parser(
            Arc::new(torrent::inspect_metainfo),
            RESULT_TTL,
            PARSE_BUDGET,
        )?;
        inspector.tracker_policy = policy;
        Ok(inspector)
    }

    fn with_parser(parse: Arc<Parse>, ttl: Duration, parse_budget: Duration) -> io::Result<Self> {
        let inner = Arc::new(Inner {
            registry: Mutex::new(Registry::default()),
            wake: Condvar::new(),
        });
        let worker_inner = Arc::clone(&inner);
        let reaper = thread::Builder::new()
            .name("nexum-inspection-reaper".into())
            .spawn(move || reap(worker_inner))?;
        Ok(Self {
            inner,
            reaper: Mutex::new(Some(reaper)),
            parse,
            ttl,
            parse_budget,
            tracker_policy: None,
        })
    }
    pub(super) fn shutdown_guard(self: &Arc<Self>) -> ShutdownGuard {
        ShutdownGuard(Arc::clone(self))
    }
    pub(super) fn shutdown(&self) {
        {
            let mut registry = self
                .inner
                .registry
                .lock()
                .expect("inspection registry poisoned");
            registry.stopped = true;
            for job in registry.jobs.values() {
                job.cancel.store(true, Ordering::Release);
            }
            self.inner.wake.notify_all();
        }
        // Never hold the registry/Core lock while joining work.
        if let Some(reaper) = self
            .reaper
            .lock()
            .expect("inspection reaper poisoned")
            .take()
        {
            let _ = reaper.join();
        }
    }

    pub(super) fn capabilities(&self, tls: bool, principal: Principal) -> Value {
        let mut capabilities = json!({"version": 1, "sources": ["metainfo_base64", "magnet_peer"], "max_metainfo_bytes": torrent::MAX_METAINFO_BYTES,
            "max_files": torrent::MAX_FILES, "max_pieces": torrent::MAX_PIECES,
            "max_bencode_depth": torrent::MAX_DEPTH, "max_bencode_nodes": torrent::MAX_NODES,
            "max_path_depth": torrent::MAX_PATH_DEPTH, "max_component_bytes": torrent::MAX_COMPONENT_BYTES,
            "max_active": MAX_ACTIVE, "max_records": MAX_RECORDS, "parse_timeout_seconds": PARSE_BUDGET.as_secs(), "ttl_seconds": RESULT_TTL.as_secs(),
            "magnet": {"max_bytes": magnet::MAX_MAGNET_BYTES, "max_peers": 1, "discovery": false, "timeout_seconds": metadata::METADATA_TIMEOUT.as_secs(), "max_frame_bytes": metadata::MAX_FRAME_BYTES, "max_header_bytes": metadata::MAX_HEADER_BYTES, "max_frames": metadata::MAX_FRAMES}});
        if self.tracker_policy_for(tls, principal).is_some() {
            capabilities["sources"]
                .as_array_mut()
                .expect("inspection sources array")
                .push(json!("magnet_udp_tracker"));
            capabilities["magnet_udp_tracker"] = json!({
                "policy": "endpoint_allowlist_v1", "literal_only": true, "dns": false,
                "max_trackers": 1, "max_returned_peers": udp_tracker::MAX_PEERS,
                "max_peers": tracker_selection::MAX_ATTEMPTED_PEERS,
                "max_request_bytes": udp_tracker::MAX_REQUEST, "max_reply_bytes": udp_tracker::MAX_REPLY,
                "max_datagrams": udp_tracker::MAX_DATAGRAMS, "timeout_seconds": metadata::METADATA_TIMEOUT.as_secs(),
                "tracker_timeout_seconds": TRACKER_TIMEOUT.as_secs(), "peer_timeout_seconds": TRACKER_PEER_TIMEOUT.as_secs(),
            });
        }
        capabilities
    }

    fn tracker_policy_for(&self, tls: bool, principal: Principal) -> Option<&EndpointPolicy> {
        self.tracker_policy
            .as_ref()
            .filter(|_| tls && principal == Principal::Authenticated)
    }

    #[cfg(test)]
    pub(super) fn begin(
        &self,
        principal: Principal,
        params: &Value,
    ) -> Result<Value, RpcErrorObject> {
        self.begin_with_transport(principal, params, false)
    }

    pub(super) fn begin_with_transport(
        &self,
        principal: Principal,
        params: &Value,
        tls: bool,
    ) -> Result<Value, RpcErrorObject> {
        let object = params.as_object().ok_or_else(|| {
            RpcErrorObject::invalid_params("expected metainfo_base64 or magnet and peer")
        })?;
        let source = if object.len() == 1 && object.contains_key("metainfo_base64") {
            let encoded = object["metainfo_base64"]
                .as_str()
                .ok_or_else(|| RpcErrorObject::invalid_params("expected only metainfo_base64"))?;
            if encoded.len() > MAX_ENCODED {
                return Err(RpcErrorObject::invalid_params("metainfo exceeds 512 KiB"));
            }
            Source::Metainfo(encoded.to_owned())
        } else if object.len() == 2 && object.contains_key("magnet") && object.contains_key("peer")
        {
            let identity = object["magnet"]
                .as_str()
                .ok_or_else(|| RpcErrorObject::invalid_params("invalid Magnet input"))
                .and_then(|source| {
                    magnet::parse_magnet(source)
                        .map_err(|_| RpcErrorObject::invalid_params("invalid Magnet input"))
                })?;
            let peer = object["peer"]
                .as_str()
                .and_then(|peer| peer.parse().ok())
                .filter(|peer| metadata::valid_peer(*peer))
                .ok_or_else(|| {
                    RpcErrorObject::invalid_params("expected one literal metadata peer")
                })?;
            Source::Magnet(identity, peer)
        } else if object.len() == 2
            && object.contains_key("magnet")
            && object.contains_key("tracker_index")
        {
            let policy = self
                .tracker_policy_for(tls, principal)
                .ok_or_else(|| RpcErrorObject::invalid_params("magnet_udp_tracker_unavailable"))?;
            let index = object["tracker_index"]
                .as_u64()
                .ok_or_else(|| RpcErrorObject::invalid_params("invalid_tracker_index"))?;
            let magnet = object["magnet"]
                .as_str()
                .ok_or_else(|| RpcErrorObject::invalid_params("invalid_magnet_input"))?;
            let tracker = tracker_selection::select(magnet, index)
                .map_err(|error| RpcErrorObject::invalid_params(error.code()))?;
            if !policy.allows_tracker(tracker.endpoint()) {
                return Err(RpcErrorObject::invalid_params("tracker_endpoint_denied"));
            }
            Source::Tracker(tracker, policy.clone())
        } else {
            return Err(RpcErrorObject::invalid_params(
                "expected metainfo_base64 or magnet and peer",
            ));
        };
        // Reserve under the same lock as spawn, so concurrent clients cannot
        // exceed quotas. Invalid input/spawn/entropy failure leaves no record.
        let mut registry = self
            .inner
            .registry
            .lock()
            .expect("inspection registry poisoned");
        if registry.stopped {
            return Err(RpcErrorObject::internal_error(
                "inspection service is stopped",
            ));
        }
        if registry.jobs.len() >= MAX_RECORDS
            || registry
                .jobs
                .values()
                .filter(|job| job.worker.is_some() || job.joining)
                .count()
                >= MAX_ACTIVE
        {
            return Err(exhausted());
        }
        let raw = if let Source::Metainfo(encoded) = &source {
            let raw = STANDARD
                .decode(encoded)
                .map_err(|_| RpcErrorObject::invalid_params("invalid metainfo base64"))?;
            if raw.len() > torrent::MAX_METAINFO_BYTES {
                return Err(RpcErrorObject::invalid_params("metainfo exceeds 512 KiB"));
            }
            raw
        } else {
            Vec::new()
        };
        let mut random = [0_u8; 16];
        getrandom::fill(&mut random)
            .map_err(|_| RpcErrorObject::internal_error("could not generate inspection ID"))?;
        let id = random
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        if registry.jobs.contains_key(&id) {
            return Err(RpcErrorObject::internal_error("inspection ID collision"));
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let parse = Arc::clone(&self.parse);
        let network = !matches!(source, Source::Metainfo(_));
        let phase = if network { "metadata" } else { "parsing" };
        let deadline = Instant::now()
            + if network {
                metadata::METADATA_TIMEOUT
            } else {
                self.parse_budget
            };
        // Independent entropy: a remote peer must never learn an inspection ID.
        let mut peer_id = [0; 20];
        if network {
            getrandom::fill(&mut peer_id).map_err(|_| {
                RpcErrorObject::internal_error("could not generate metadata peer ID")
            })?;
        }
        let worker = thread::Builder::new()
            .name("nexum-metainfo".into())
            .spawn(move || {
                let (raw, summary) = match source {
                    Source::Magnet(identity, peer) => metadata::fetch_magnet_metadata(
                        identity,
                        peer,
                        peer_id,
                        &worker_cancel,
                        deadline,
                    )
                    .map_err(MetadataError::code)?
                    .into_parts(),
                    Source::Tracker(tracker, policy) => {
                        inspect_tracker(tracker, &policy, peer_id, &worker_cancel, deadline)?
                            .into_parts()
                    }
                    Source::Metainfo(_) => {
                        let summary = parse(&raw, &worker_cancel, deadline)
                            .map_err(|error| MetadataError::from(error).code())?;
                        (raw, summary)
                    }
                };
                Ok(Inspected { _raw: raw, summary })
            })
            .map_err(|_| RpcErrorObject::internal_error("could not start inspection worker"))?;
        registry.jobs.insert(
            id.clone(),
            Job {
                principal,
                expires: Instant::now() + self.ttl,
                cancel,
                worker: Some(worker),
                joining: false,
                phase,
                error: None,
                result: None,
            },
        );
        self.inner.wake.notify_all();
        Ok(json!({"inspection_id": id}))
    }

    pub(super) fn status(&self, principal: Principal, id: &str) -> Result<Value, RpcErrorObject> {
        let registry = self
            .inner
            .registry
            .lock()
            .expect("inspection registry poisoned");
        let job = registry
            .jobs
            .get(id)
            .filter(|job| {
                job.principal == principal && Instant::now() < job.expires && !registry.stopped
            })
            .ok_or_else(not_found)?;
        let mut status = json!({"inspection_id": id, "phase": job.phase});
        if let Some(result) = &job.result {
            status["result"] = serde_json::to_value(&result.summary).expect("summary serializes");
        }
        if let Some(error) = job.error {
            status["error"] = json!({"code": error});
        }
        Ok(status)
    }

    pub(super) fn cancel(&self, principal: Principal, id: &str) -> Result<Value, RpcErrorObject> {
        let mut registry = self
            .inner
            .registry
            .lock()
            .expect("inspection registry poisoned");
        loop {
            let stopped = registry.stopped;
            let job = registry
                .jobs
                .get_mut(id)
                .filter(|job| {
                    job.principal == principal && Instant::now() < job.expires && !stopped
                })
                .ok_or_else(not_found)?;
            job.cancel.store(true, Ordering::Release);
            if job.joining {
                registry = self
                    .inner
                    .wake
                    .wait(registry)
                    .expect("inspection registry poisoned");
                continue;
            }
            let worker = job.worker.take();
            job.joining = worker.is_some();
            drop(registry);
            if let Some(worker) = worker {
                let _ = worker.join();
            }
            let mut registry = self
                .inner
                .registry
                .lock()
                .expect("inspection registry poisoned");
            if let Some(job) = registry.jobs.get_mut(id) {
                job.joining = false;
                job.phase = "cancelled";
                job.error = None;
                job.result = None;
            }
            self.inner.wake.notify_all();
            return Ok(json!({"cancelled": true}));
        }
    }
}
impl Drop for Inspector {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn inspect_tracker(
    tracker: SelectedTracker,
    policy: &EndpointPolicy,
    peer_id: [u8; 20],
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<metadata::FetchedMetadata, &'static str> {
    let identity = tracker.identity();
    let candidates = udp_tracker::discover(
        tracker.endpoint(),
        identity,
        peer_id,
        tracker.url_data(),
        cancel,
        deadline.min(Instant::now() + TRACKER_TIMEOUT),
    );
    drop(tracker);
    tracker_budget(cancel, deadline)?;
    let candidates = candidates.map_err(udp_tracker::Error::code)?;
    if candidates.is_empty() {
        return Err("tracker_no_peers");
    }
    let peers = policy.authorized_peers(candidates);
    if peers.is_empty() {
        return Err("tracker_no_authorized_peers");
    }
    for peer in peers {
        tracker_budget(cancel, deadline)?;
        let result = metadata::fetch_magnet_metadata(
            identity,
            peer,
            peer_id,
            cancel,
            deadline.min(Instant::now() + TRACKER_PEER_TIMEOUT),
        );
        tracker_budget(cancel, deadline)?;
        if let Ok(result) = result {
            return Ok(result);
        }
    }
    Err("metadata_peers_exhausted")
}

fn tracker_budget(cancel: &AtomicBool, deadline: Instant) -> Result<(), &'static str> {
    if cancel.load(Ordering::Acquire) {
        Err(MetadataError::Cancelled.code())
    } else if Instant::now() >= deadline {
        Err(MetadataError::DeadlineExceeded.code())
    } else {
        Ok(())
    }
}

fn reap(inner: Arc<Inner>) {
    loop {
        let mut registry = inner.registry.lock().expect("inspection registry poisoned");
        let now = Instant::now();
        let stopped = registry.stopped;
        let mut joins = Vec::new();
        let previous_records = registry.jobs.len();
        registry.jobs.retain(|id, job| {
            let expired = stopped || now >= job.expires;
            if expired {
                job.cancel.store(true, Ordering::Release);
            }
            if job
                .worker
                .as_ref()
                .is_some_and(|worker| expired || worker.is_finished())
            {
                job.joining = true;
                joins.push((id.clone(), job.worker.take().expect("worker present")));
            }
            !expired || job.joining
        });
        if registry.jobs.len() != previous_records {
            inner.wake.notify_all();
        }
        if !joins.is_empty() {
            drop(registry);
            for (id, worker) in joins {
                let outcome = worker.join();
                let mut registry = inner.registry.lock().expect("inspection registry poisoned");
                if let Some(job) = registry.jobs.get_mut(&id) {
                    job.joining = false;
                    if job.cancel.load(Ordering::Acquire) {
                        job.phase = "cancelled";
                        job.result = None;
                    } else {
                        match outcome {
                            Ok(Ok(result)) => {
                                job.phase = "ready";
                                job.result = Some(result);
                            }
                            Ok(Err(error)) => {
                                job.phase = "failed";
                                job.error = Some(error);
                            }
                            Err(_) => {
                                job.phase = "failed";
                                job.error = Some("inspection_worker_failed");
                            }
                        }
                    }
                }
                inner.wake.notify_all();
            }
            continue;
        }
        if stopped && registry.jobs.is_empty() {
            return;
        }
        let wait = registry
            .jobs
            .values()
            .map(|job| job.expires.saturating_duration_since(now))
            .min()
            .unwrap_or(RESULT_TTL);
        let wait = if registry
            .jobs
            .values()
            .any(|job| job.worker.is_some() || job.joining)
        {
            wait.min(REAP_INTERVAL)
        } else {
            wait
        };
        let wait = if wait.is_zero() { REAP_INTERVAL } else { wait };
        let _ = inner
            .wake
            .wait_timeout(registry, wait)
            .expect("inspection registry poisoned");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Barrier, mpsc};

    #[test]
    fn explicit_magnet_inspection_is_owned_and_cancellable() {
        let peer = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let inspector = Inspector::new().unwrap();
        let started = inspector
            .begin(
                Principal::Anonymous,
                &json!({
                    "magnet": "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567",
                    "peer": peer.local_addr().unwrap().to_string()
                }),
            )
            .expect("explicit Magnet inspection must be accepted");
        let inspection = started["inspection_id"].as_str().unwrap();
        inspector.cancel(Principal::Anonymous, inspection).unwrap();
        assert_eq!(
            inspector.status(Principal::Anonymous, inspection).unwrap()["phase"],
            "cancelled"
        );
        inspector.shutdown();
    }

    #[test]
    fn expiring_magnet_inspection_closes_and_joins_the_actual_peer() {
        use std::io::Read;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        let peer = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut handshake = [0; 68];
            stream.read_exact(&mut handshake).unwrap();
            let mut b = [0];
            assert_eq!(stream.read(&mut b).unwrap(), 0);
            tx.send(()).unwrap();
        });
        let inspector = Inspector::with_parser(
            Arc::new(torrent::inspect_metainfo),
            Duration::from_millis(500),
            PARSE_BUDGET,
        )
        .unwrap();
        let started=inspector.begin(Principal::Anonymous,&json!({"magnet":"magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567","peer":address.to_string()})).unwrap();
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        peer.join().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !inspector.inner.registry.lock().unwrap().jobs.is_empty() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            inspector
                .status(
                    Principal::Anonymous,
                    started["inspection_id"].as_str().unwrap()
                )
                .unwrap_err()
                .code,
            -32031
        );
        inspector.shutdown();
    }

    #[test]
    fn expiring_tracker_inspection_joins_before_any_announce() {
        use std::net::UdpSocket;
        let tracker = UdpSocket::bind("127.0.0.1:0").unwrap();
        tracker
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let endpoint = tracker.local_addr().unwrap();
        let (connect_seen_tx, connect_seen_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let tracker_worker = thread::spawn(move || {
            let mut request = [0; 1200];
            let (length, source) = tracker.recv_from(&mut request).unwrap();
            assert_eq!(length, 16);
            assert_eq!(u32::from_be_bytes(request[8..12].try_into().unwrap()), 0);
            connect_seen_tx
                .send((source, request[12..16].to_vec()))
                .unwrap();
            release_rx.recv_timeout(Duration::from_secs(2)).unwrap();

            let mut response = Vec::new();
            response.extend_from_slice(&0_u32.to_be_bytes());
            response.extend_from_slice(&request[12..16]);
            response.extend_from_slice(&0x0102030405060708_u64.to_be_bytes());
            tracker.send_to(&response, source).unwrap();
            tracker
                .set_read_timeout(Some(Duration::from_millis(250)))
                .unwrap();
            assert!(
                matches!(
                    tracker.recv_from(&mut request),
                    Err(error) if matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)
                ),
                "expired tracker worker sent an announce after its connect reply"
            );
        });

        let mut inspector = Inspector::with_parser(
            Arc::new(torrent::inspect_metainfo),
            Duration::from_millis(100),
            PARSE_BUDGET,
        )
        .unwrap();
        inspector.tracker_policy =
            Some(EndpointPolicy::parse(&endpoint.to_string(), &endpoint.to_string()).unwrap());
        let magnet = format!(
            "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&tr=udp://{endpoint}"
        );
        let started = inspector
            .begin_with_transport(
                Principal::Authenticated,
                &json!({"magnet":magnet,"tracker_index":0}),
                true,
            )
            .unwrap();
        let id = id(started);
        let (_, transaction) = connect_seen_rx
            .recv_timeout(Duration::from_secs(1))
            .unwrap();
        assert_eq!(transaction.len(), 4);

        let deadline = Instant::now() + Duration::from_secs(1);
        while inspector
            .inner
            .registry
            .lock()
            .unwrap()
            .jobs
            .contains_key(&id)
        {
            assert!(Instant::now() < deadline, "expired worker was not joined");
            thread::sleep(Duration::from_millis(2));
        }
        release_tx.send(()).unwrap();
        tracker_worker.join().unwrap();
        inspector.shutdown();
    }

    fn params() -> Value {
        // A three-byte, one-piece v1 torrent; only the info dictionary is hashed.
        let raw = [
            b"d4:infod6:lengthi3e4:name5:a.txt12:piece lengthi4e6:pieces20:".as_slice(),
            &[0; 20],
            b"ee",
        ]
        .concat();
        json!({"metainfo_base64": STANDARD.encode(raw)})
    }
    fn id(value: Value) -> String {
        value["inspection_id"].as_str().unwrap().to_owned()
    }
    fn terminal(inspector: &Inspector, principal: Principal, id: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let status = inspector.status(principal, id).unwrap();
            if status["phase"] != "parsing" {
                return status;
            }
            assert!(Instant::now() < deadline, "inspection failed to terminate");
            thread::sleep(Duration::from_millis(1));
        }
    }

    struct Gate {
        counts: Mutex<(usize, usize)>,
        wake: Condvar,
        release: AtomicBool,
    }
    impl Gate {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                counts: Mutex::new((0, 0)),
                wake: Condvar::new(),
                release: AtomicBool::new(false),
            })
        }
        fn parser(self: &Arc<Self>) -> Arc<Parse> {
            let gate = Arc::clone(self);
            Arc::new(move |bytes, cancel, deadline| {
                let mut counts = gate.counts.lock().unwrap();
                counts.0 += 1;
                gate.wake.notify_all();
                while !cancel.load(Ordering::Acquire)
                    && !gate.release.load(Ordering::Acquire)
                    && Instant::now() < deadline
                {
                    counts = gate
                        .wake
                        .wait_timeout(counts, Duration::from_millis(2))
                        .unwrap()
                        .0;
                }
                if cancel.load(Ordering::Acquire) {
                    counts.1 += 1;
                    gate.wake.notify_all();
                    // Hold the actual worker after cancellation was observed.
                    // A cancel/expiry/shutdown reply cannot precede this exit.
                    while !gate.release.load(Ordering::Acquire) && Instant::now() < deadline {
                        counts = gate
                            .wake
                            .wait_timeout(counts, Duration::from_millis(2))
                            .unwrap()
                            .0;
                    }
                }
                drop(counts);
                torrent::inspect_metainfo(bytes, cancel, deadline)
            })
        }
        fn wait(&self, entered: usize, cancelled: usize) {
            let deadline = Instant::now() + Duration::from_secs(1);
            let mut counts = self.counts.lock().unwrap();
            while counts.0 < entered || counts.1 < cancelled {
                let remaining = deadline.saturating_duration_since(Instant::now());
                assert!(
                    !remaining.is_zero(),
                    "worker did not reach the controlled boundary"
                );
                counts = self.wake.wait_timeout(counts, remaining).unwrap().0;
            }
        }
        fn open(&self) {
            self.release.store(true, Ordering::Release);
            self.wake.notify_all();
        }
    }

    #[test]
    fn concurrent_begins_reserve_only_two_actual_workers() {
        let gate = Gate::new();
        let inspector = Arc::new(
            Inspector::with_parser(
                gate.parser(),
                Duration::from_secs(30),
                Duration::from_secs(3),
            )
            .unwrap(),
        );
        let barrier = Arc::new(Barrier::new(9));
        let clients = (0..8)
            .map(|_| {
                let inspector = Arc::clone(&inspector);
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    barrier.wait();
                    inspector.begin(Principal::Anonymous, &params())
                })
            })
            .collect::<Vec<_>>();
        barrier.wait();
        let results = clients
            .into_iter()
            .map(|client| client.join().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 2);
        assert!(
            results
                .iter()
                .filter_map(|r| r.as_ref().err())
                .all(|e| e.code == -32030)
        );
        gate.wait(2, 0);
        gate.open();
        for result in results.into_iter().filter_map(Result::ok) {
            assert_eq!(
                terminal(&inspector, Principal::Anonymous, &id(result))["phase"],
                "ready"
            );
        }
        assert!(inspector.begin(Principal::Anonymous, &params()).is_ok());
    }

    #[test]
    fn cancel_joins_before_reply_and_keeps_reservations_until_exit() {
        let gate = Gate::new();
        let inspector = Arc::new(
            Inspector::with_parser(
                gate.parser(),
                Duration::from_secs(30),
                Duration::from_secs(3),
            )
            .unwrap(),
        );
        let first = id(inspector.begin(Principal::Anonymous, &params()).unwrap());
        let second = id(inspector.begin(Principal::Anonymous, &params()).unwrap());
        gate.wait(2, 0);
        let worker_inspector = Arc::clone(&inspector);
        let worker_id = first.clone();
        let (sent, received) = mpsc::channel();
        let caller = thread::spawn(move || {
            let result = worker_inspector.cancel(Principal::Anonymous, &worker_id);
            sent.send(result).unwrap();
        });
        gate.wait(2, 1);
        assert!(matches!(
            received.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        assert_eq!(
            inspector
                .begin(Principal::Anonymous, &params())
                .unwrap_err()
                .code,
            -32030
        );
        gate.open();
        assert_eq!(
            received
                .recv_timeout(Duration::from_secs(1))
                .unwrap()
                .unwrap()["cancelled"],
            true
        );
        caller.join().unwrap();
        let status = inspector.status(Principal::Anonymous, &first).unwrap();
        assert_eq!(status["phase"], "cancelled");
        assert!(status.get("result").is_none());
        assert_eq!(
            inspector.cancel(Principal::Anonymous, &first).unwrap()["cancelled"],
            true
        );
        assert_eq!(
            terminal(&inspector, Principal::Anonymous, &second)["phase"],
            "ready"
        );
        assert!(inspector.begin(Principal::Anonymous, &params()).is_ok());
    }

    #[test]
    fn expiry_cancels_and_joins_without_status_driving_cleanup() {
        let gate = Gate::new();
        let inspector = Inspector::with_parser(
            gate.parser(),
            Duration::from_millis(60),
            Duration::from_secs(3),
        )
        .unwrap();
        let id = id(inspector.begin(Principal::Anonymous, &params()).unwrap());
        gate.wait(1, 1);
        assert_eq!(
            inspector
                .status(Principal::Anonymous, &id)
                .unwrap_err()
                .code,
            -32031
        );
        assert!(
            inspector
                .inner
                .registry
                .lock()
                .unwrap()
                .jobs
                .get(&id)
                .unwrap()
                .joining
        );
        gate.open();
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut registry = inspector.inner.registry.lock().unwrap();
        while !registry.jobs.is_empty() {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero());
            registry = inspector.inner.wake.wait_timeout(registry, left).unwrap().0;
        }
        drop(registry);
        assert_eq!(
            inspector
                .cancel(Principal::Anonymous, &id)
                .unwrap_err()
                .code,
            -32031
        );
    }

    #[test]
    fn shutdown_guard_waits_for_actual_exit_and_rejects_new_work() {
        let gate = Gate::new();
        let inspector = Arc::new(
            Inspector::with_parser(
                gate.parser(),
                Duration::from_secs(30),
                Duration::from_secs(3),
            )
            .unwrap(),
        );
        inspector.begin(Principal::Anonymous, &params()).unwrap();
        gate.wait(1, 0);
        let guard = inspector.shutdown_guard();
        let (sent, received) = mpsc::channel();
        let shutdown = thread::spawn(move || {
            drop(guard);
            sent.send(()).unwrap();
        });
        gate.wait(1, 1);
        assert!(matches!(
            received.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        assert!(inspector.begin(Principal::Anonymous, &params()).is_err());
        gate.open();
        received.recv_timeout(Duration::from_secs(1)).unwrap();
        shutdown.join().unwrap();
        assert!(inspector.inner.registry.lock().unwrap().jobs.is_empty());
        inspector.shutdown();
    }

    #[test]
    fn principal_limits_and_invalid_inputs_are_isolated() {
        let inspector = Inspector::new().unwrap();
        for value in [
            json!({"path":"sentinel-passkey"}),
            json!({"magnet":"sentinel-passkey"}),
            json!({"metainfo_base64":"??"}),
            json!({"metainfo_base64":"", "extra":true}),
            json!({"metainfo_base64":STANDARD.encode(vec![0; torrent::MAX_METAINFO_BYTES+1])}),
        ] {
            let error = inspector.begin(Principal::Anonymous, &value).unwrap_err();
            assert_eq!(error.code, -32602);
            assert!(!format!("{error:?}").contains("sentinel-passkey"));
        }
        assert!(inspector.inner.registry.lock().unwrap().jobs.is_empty());
        let own = id(inspector
            .begin(Principal::Authenticated, &params())
            .unwrap());
        assert_eq!(
            inspector.status(Principal::Anonymous, &own).unwrap_err(),
            not_found()
        );
        assert_eq!(
            inspector.cancel(Principal::Anonymous, &own).unwrap_err(),
            not_found()
        );
        assert_eq!(
            terminal(&inspector, Principal::Authenticated, &own)["phase"],
            "ready"
        );
        let other = Inspector::new().unwrap();
        assert_eq!(
            other.status(Principal::Authenticated, &own).unwrap_err(),
            not_found()
        );
        for _ in 1..MAX_RECORDS {
            let id = id(inspector
                .begin(Principal::Authenticated, &params())
                .unwrap());
            terminal(&inspector, Principal::Authenticated, &id);
        }
        assert_eq!(
            inspector
                .begin(Principal::Authenticated, &params())
                .unwrap_err()
                .code,
            -32030
        );
    }

    #[test]
    fn parser_failures_and_deadlines_are_terminal_and_free_active_slots() {
        let inspector = Inspector::new().unwrap();
        let bad = id(inspector
            .begin(
                Principal::Anonymous,
                &json!({"metainfo_base64":STANDARD.encode(b"sentinel-passkey")}),
            )
            .unwrap());
        let status = terminal(&inspector, Principal::Anonymous, &bad);
        assert_eq!(status["phase"], "failed");
        assert_eq!(status["error"]["code"], "invalid_bencode");
        assert!(!status.to_string().contains("sentinel-passkey"));
        let deadline = Inspector::with_parser(
            Arc::new(torrent::inspect_metainfo),
            RESULT_TTL,
            Duration::ZERO,
        )
        .unwrap();
        let expired = id(deadline.begin(Principal::Anonymous, &params()).unwrap());
        assert_eq!(
            terminal(&deadline, Principal::Anonymous, &expired)["error"]["code"],
            "inspection_deadline_exceeded"
        );
        let valid = id(inspector.begin(Principal::Anonymous, &params()).unwrap());
        assert_eq!(
            terminal(&inspector, Principal::Anonymous, &valid)["phase"],
            "ready"
        );
    }
}
