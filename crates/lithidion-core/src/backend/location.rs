//! The device's location through the location portal, shared by weather and watch app scripts.
//!
//! The portal keeps a session open until it is closed, and ashpd does not close one on drop, so
//! each session runs in a task of its own that always closes it. Requests at the same accuracy
//! share one session, and recent fixes and failures are reused, so few sessions are opened.

use anyhow::{anyhow, Context, Result};
use futures::future::{BoxFuture, FutureExt, Shared};
use futures::stream::BoxStream;
use futures::StreamExt;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::time::Instant;

/// How long the portal is given for a fix.
const WAIT: Duration = Duration::from_secs(60);
/// For each portal call, which can hang if the portal restarts.
const CALL: Duration = Duration::from_secs(10);
/// Starting can wait on a permission dialog.
const START: Duration = Duration::from_secs(180);
/// A fix this recent is reused whatever the caller asks for.
const FRESH: Duration = Duration::from_secs(60);
/// A failure is given again for this long instead of asking the portal.
const BACKOFF: Duration = Duration::from_secs(30);
/// A city lookup with nothing by then asks for an exact fix.
const FALLBACK: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq)]
pub struct Fix {
    pub latitude: f64,
    pub longitude: f64,
    /// Metres.
    pub accuracy: f64,
    pub description: Option<String>,
    /// Milliseconds since the Unix epoch.
    pub timestamp: i64,
}

/// A fix the portal sent, and the session it was for.
pub struct Located {
    pub session: String,
    pub fix: Fix,
}

/// The location portal's sessions.
pub trait Portal: Send + Sync + 'static {
    type Session: Send + Sync + 'static;
    fn create(&self, exact: bool) -> impl Future<Output = Result<Self::Session>> + Send;
    fn id(session: &Self::Session) -> String;
    /// Every fix sent on the connection, for any session.
    fn updates(&self, session: &Self::Session) -> impl Future<Output = Result<BoxStream<'static, Located>>> + Send;
    fn start(&self, session: &Self::Session) -> impl Future<Output = Result<()>> + Send;
    fn close(&self, session: Self::Session) -> impl Future<Output = ()> + Send;
}

/// One session from creation to close, or until `stop`, which gives `None`.
async fn session<P: Portal>(portal: &P, exact: bool, stop: impl Future<Output = ()>) -> Result<Option<Fix>> {
    let session = bounded(CALL, portal.create(exact)).await?;
    let id = P::id(&session);
    let lookup = async {
        let mut updates = bounded(CALL, portal.updates(&session)).await?;
        bounded(START, portal.start(&session)).await.context("location was not allowed")?;
        let mine = async {
            while let Some(u) = updates.next().await {
                if u.session == id {
                    return Some(u.fix);
                }
            }
            None
        };
        tokio::time::timeout(WAIT, mine)
            .await
            .map_err(|_| anyhow!("the location did not arrive"))?
            .ok_or_else(|| anyhow!("the location did not arrive"))
    };
    let result = tokio::select! {
        r = lookup => r.map(Some),
        _ = stop => Ok(None),
    };
    if tokio::time::timeout(CALL, portal.close(session)).await.is_err() {
        tracing::info!("location session close did not answer");
    }
    result
}

async fn bounded<T>(limit: Duration, call: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(limit, call).await.map_err(|_| anyhow!("the location portal did not answer"))?
}

type Pending = Shared<BoxFuture<'static, Result<Fix, String>>>;
type Closed = Shared<BoxFuture<'static, ()>>;

struct Lookup {
    /// Tells this lookup apart from a later one at the same accuracy.
    n: u64,
    pending: Pending,
    closed: Closed,
    /// Makes a city lookup give way to an exact one.
    give_way: Option<tokio::sync::oneshot::Sender<()>>,
}

#[derive(Default)]
struct State {
    /// By accuracy (`true` for exact).
    pending: HashMap<bool, Lookup>,
    fixes: HashMap<bool, (Instant, Fix)>,
    failures: HashMap<bool, (Instant, String)>,
    next: u64,
}

pub struct Locator<P: Portal> {
    portal: Arc<P>,
    state: Arc<Mutex<State>>,
}

impl<P: Portal> Locator<P> {
    pub fn new(portal: P) -> Locator<P> {
        Locator { portal: Arc::new(portal), state: Arc::default() }
    }

    /// A fix to the street when `exact`, else to the city, no older than `max_age` or a minute,
    /// whichever is longer.
    pub async fn locate(&self, exact: bool, max_age: Duration) -> Result<Fix> {
        let pending = {
            let mut s = self.state.lock().expect("not poisoned");
            let max_age = max_age.max(FRESH);
            // An exact fix also answers a request for the city, never the other way round.
            let usable = if exact { &[true][..] } else { &[false, true][..] };
            let recent =
                usable.iter().filter_map(|a| s.fixes.get(a)).filter(|(at, _)| at.elapsed() <= max_age).min_by_key(|(at, _)| at.elapsed());
            if let Some((_, fix)) = recent {
                return Ok(fix.clone());
            }
            if let Some((at, e)) = s.failures.get(&exact) {
                if at.elapsed() < BACKOFF {
                    return Err(anyhow!(e.clone()));
                }
            }
            // One lookup at a time: one app's portal sessions may share a GeoClue client, so
            // closing one could stop the others.
            if let Some(l) = s.pending.get(&true) {
                l.pending.clone()
            } else if let Some(l) = s.pending.get_mut(&false) {
                if exact {
                    if let Some(give_way) = l.give_way.take() {
                        let _ = give_way.send(());
                    }
                    let after = l.closed.clone();
                    begin(&self.portal, &self.state, &mut s, true, Some(after))
                } else {
                    l.pending.clone()
                }
            } else {
                begin(&self.portal, &self.state, &mut s, exact, None)
            }
        };
        pending.await.map_err(|e| anyhow!(e))
    }
}

/// Starts a lookup once `after` has closed. A city lookup that finds nothing within `FALLBACK`,
/// or is asked to give way, ends with the exact lookup's answer instead.
fn begin<P: Portal>(portal: &Arc<P>, state: &Arc<Mutex<State>>, s: &mut State, exact: bool, after: Option<Closed>) -> Pending {
    s.next += 1;
    let n = s.next;
    let (closed_tx, closed_rx) = tokio::sync::oneshot::channel::<()>();
    let (give_way, gave_way) = tokio::sync::oneshot::channel::<()>();
    let (portal, state) = (portal.clone(), state.clone());
    // Spawned so a caller that gives up cannot keep the session from closing.
    let task = tokio::spawn(async move {
        if let Some(after) = after {
            after.await;
        }
        let began = Instant::now();
        let stop = async move {
            if exact {
                std::future::pending::<()>().await
            }
            tokio::select! {
                _ = gave_way => {}
                _ = tokio::time::sleep(FALLBACK) => {}
            }
        };
        let found = session(portal.as_ref(), exact, stop).await;
        let _ = closed_tx.send(());
        let result = match found {
            Ok(Some(fix)) => Ok(fix),
            Err(e) => Err(format!("{e:#}")),
            Ok(None) => {
                let exact_lookup = {
                    let mut s = state.lock().expect("not poisoned");
                    match s.pending.get(&true) {
                        Some(l) => l.pending.clone(),
                        None => begin(&portal, &state, &mut s, true, None),
                    }
                };
                tokio::time::timeout(WAIT.saturating_sub(began.elapsed()), exact_lookup)
                    .await
                    .unwrap_or_else(|_| Err("the location did not arrive".to_string()))
            }
        };
        let mut s = state.lock().expect("not poisoned");
        if s.pending.get(&exact).is_some_and(|l| l.n == n) {
            s.pending.remove(&exact);
        }
        match &result {
            Ok(fix) => {
                s.fixes.insert(exact, (Instant::now(), fix.clone()));
                s.failures.remove(&exact);
            }
            Err(e) => {
                s.failures.insert(exact, (Instant::now(), e.clone()));
            }
        }
        result
    });
    let pending: Pending = async move { task.await.unwrap_or_else(|e| Err(format!("the location lookup stopped: {e}"))) }.boxed().shared();
    let closed: Closed = closed_rx.map(|_| ()).boxed().shared();
    s.pending.insert(exact, Lookup { n, pending: pending.clone(), closed, give_way: (!exact).then_some(give_way) });
    pending
}

/// The location portal through ashpd.
pub struct Ashpd;

pub struct AshpdSession {
    proxy: ashpd::desktop::location::LocationProxy,
    session: ashpd::desktop::Session<ashpd::desktop::location::LocationProxy>,
}

impl Portal for Ashpd {
    type Session = AshpdSession;

    async fn create(&self, exact: bool) -> Result<AshpdSession> {
        use ashpd::desktop::location::{Accuracy, CreateSessionOptions, LocationProxy};
        let proxy = LocationProxy::new().await.context("the location portal is not available")?;
        let accuracy = if exact { Accuracy::Exact } else { Accuracy::City };
        let session = proxy.create_session(CreateSessionOptions::default().set_accuracy(accuracy)).await?;
        Ok(AshpdSession { proxy, session })
    }

    fn id(s: &AshpdSession) -> String {
        // The session's path is not public, but it serializes as one.
        serde_json::to_value(&s.session).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()
    }

    async fn updates(&self, s: &AshpdSession) -> Result<BoxStream<'static, Located>> {
        let stream = s.proxy.receive_location_updated().await?;
        Ok(stream
            .map(|l| Located {
                session: l.session_handle().to_string(),
                fix: Fix {
                    latitude: l.latitude(),
                    longitude: l.longitude(),
                    accuracy: l.accuracy(),
                    description: l.description().filter(|d| !d.is_empty()).map(str::to_string),
                    timestamp: chrono::Utc::now().timestamp_millis(),
                },
            })
            .boxed())
    }

    async fn start(&self, s: &AshpdSession) -> Result<()> {
        // A denial arrives as the request's response, not as an error from the call.
        s.proxy.start(&s.session, None, Default::default()).await?.response()?;
        Ok(())
    }

    async fn close(&self, s: AshpdSession) {
        if let Err(e) = s.session.close().await {
            tracing::info!(error = %e, "location session not closed");
        }
    }
}

pub fn locator() -> &'static Locator<Ashpd> {
    static LOCATOR: OnceLock<Locator<Ashpd>> = OnceLock::new();
    LOCATOR.get_or_init(|| Locator::new(Ashpd))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::broadcast;

    #[derive(Clone, Copy, PartialEq)]
    enum Behaviour {
        Answer,
        FailStart,
        Silent,
        /// The portal never answers the start.
        Hang,
        /// Answers a moment later, first for another session.
        AnswerLate,
        /// Answers exact sessions only, as GPS alone would.
        ExactOnly,
    }

    struct Fake {
        behaviour: Mutex<Behaviour>,
        open: Arc<AtomicUsize>,
        /// The most sessions open at once.
        most: AtomicUsize,
        created: AtomicUsize,
        sent: broadcast::Sender<(String, bool)>,
    }

    impl Fake {
        fn new(behaviour: Behaviour) -> Fake {
            Fake {
                behaviour: Mutex::new(behaviour),
                open: Arc::default(),
                most: AtomicUsize::new(0),
                created: AtomicUsize::new(0),
                sent: broadcast::channel(16).0,
            }
        }
    }

    fn fix(exact: bool) -> Fix {
        Fix { latitude: 1.0, longitude: 2.0, accuracy: if exact { 5.0 } else { 5000.0 }, description: None, timestamp: 0 }
    }

    impl Portal for Arc<Fake> {
        type Session = (String, bool);

        async fn create(&self, exact: bool) -> Result<(String, bool)> {
            let n = self.created.fetch_add(1, Ordering::SeqCst);
            let open = self.open.fetch_add(1, Ordering::SeqCst) + 1;
            self.most.fetch_max(open, Ordering::SeqCst);
            Ok((format!("/session/{n}"), exact))
        }

        fn id(s: &(String, bool)) -> String {
            s.0.clone()
        }

        async fn updates(&self, _: &(String, bool)) -> Result<BoxStream<'static, Located>> {
            let rx = self.sent.subscribe();
            Ok(futures::stream::unfold(rx, |mut rx| async move {
                let (session, exact) = rx.recv().await.ok()?;
                Some((Located { session, fix: fix(exact) }, rx))
            })
            .boxed())
        }

        async fn start(&self, s: &(String, bool)) -> Result<()> {
            let behaviour = *self.behaviour.lock().unwrap();
            match behaviour {
                Behaviour::FailStart => Err(anyhow!("refused")),
                Behaviour::Silent => Ok(()),
                Behaviour::Hang => std::future::pending().await,
                Behaviour::Answer => {
                    let _ = self.sent.send(s.clone());
                    Ok(())
                }
                Behaviour::ExactOnly => {
                    if s.1 {
                        let _ = self.sent.send(s.clone());
                    }
                    Ok(())
                }
                Behaviour::AnswerLate => {
                    let (sent, s) = (self.sent.clone(), s.clone());
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        let _ = sent.send(("/session/other".into(), !s.1));
                        let _ = sent.send(s);
                    });
                    Ok(())
                }
            }
        }

        async fn close(&self, _: (String, bool)) {
            self.open.fetch_sub(1, Ordering::SeqCst);
        }
    }

    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn every_path_closes_its_session() {
        for behaviour in [Behaviour::Answer, Behaviour::FailStart, Behaviour::Silent] {
            let fake = Arc::new(Fake::new(behaviour));
            let l = Locator::new(fake.clone());
            let _ = l.locate(true, Duration::ZERO).await;
            settle().await;
            assert_eq!(fake.open.load(Ordering::SeqCst), 0);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_hung_start_ends_and_does_not_block_later_requests() {
        let fake = Arc::new(Fake::new(Behaviour::Hang));
        let l = Locator::new(fake.clone());
        let ended = tokio::time::timeout(START + WAIT, l.locate(true, Duration::ZERO)).await;
        assert!(ended.expect("the lookup ended").is_err());
        settle().await;
        assert_eq!(fake.open.load(Ordering::SeqCst), 0);
        *fake.behaviour.lock().unwrap() = Behaviour::Answer;
        tokio::time::sleep(BACKOFF + Duration::from_secs(1)).await;
        assert!(l.locate(true, Duration::ZERO).await.is_ok());
        assert_eq!(fake.created.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_caller_giving_up_still_closes() {
        let fake = Arc::new(Fake::new(Behaviour::Silent));
        let l = Locator::new(fake.clone());
        assert!(tokio::time::timeout(Duration::from_secs(5), l.locate(true, Duration::ZERO)).await.is_err());
        let dropped = l.locate(false, Duration::ZERO);
        drop(dropped);
        settle().await;
        assert_eq!(fake.open.load(Ordering::SeqCst), 1);
        tokio::time::sleep(WAIT + Duration::from_secs(1)).await;
        settle().await;
        assert_eq!(fake.open.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn shares_sessions_and_fixes() {
        let fake = Arc::new(Fake::new(Behaviour::AnswerLate));
        let l = Locator::new(fake.clone());
        let (a, b) = tokio::join!(l.locate(true, Duration::ZERO), l.locate(true, Duration::ZERO));
        assert_eq!(fake.created.load(Ordering::SeqCst), 1);
        // The other session's city fix came first, and was passed over.
        assert_eq!(a.unwrap().accuracy, 5.0);
        assert_eq!(b.unwrap().accuracy, 5.0);
        // An exact fix answers the city.
        assert_eq!(l.locate(false, Duration::ZERO).await.unwrap().accuracy, 5.0);
        assert_eq!(fake.created.load(Ordering::SeqCst), 1);
        tokio::time::sleep(FRESH + Duration::from_secs(1)).await;
        l.locate(true, Duration::from_secs(600)).await.unwrap();
        assert_eq!(fake.created.load(Ordering::SeqCst), 1);
        l.locate(true, Duration::ZERO).await.unwrap();
        assert_eq!(fake.created.load(Ordering::SeqCst), 2);
        settle().await;
        assert_eq!(fake.open.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_city_fix_never_answers_exact() {
        let fake = Arc::new(Fake::new(Behaviour::Answer));
        let l = Locator::new(fake.clone());
        assert_eq!(l.locate(false, Duration::ZERO).await.unwrap().accuracy, 5000.0);
        assert_eq!(l.locate(true, Duration::ZERO).await.unwrap().accuracy, 5.0);
        assert_eq!(fake.created.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn failures_are_remembered_briefly() {
        let fake = Arc::new(Fake::new(Behaviour::FailStart));
        let l = Locator::new(fake.clone());
        assert!(l.locate(true, Duration::ZERO).await.is_err());
        assert!(l.locate(true, Duration::ZERO).await.is_err());
        assert_eq!(fake.created.load(Ordering::SeqCst), 1);
        *fake.behaviour.lock().unwrap() = Behaviour::Answer;
        tokio::time::sleep(BACKOFF + Duration::from_secs(1)).await;
        assert!(l.locate(true, Duration::ZERO).await.is_ok());
        assert_eq!(fake.created.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_city_lookup_falls_back_to_exact() {
        let fake = Arc::new(Fake::new(Behaviour::ExactOnly));
        let l = Locator::new(fake.clone());
        let began = Instant::now();
        assert_eq!(l.locate(false, Duration::ZERO).await.unwrap().accuracy, 5.0);
        assert!(began.elapsed() >= FALLBACK && began.elapsed() < WAIT);
        settle().await;
        assert_eq!(fake.created.load(Ordering::SeqCst), 2);
        assert_eq!(fake.most.load(Ordering::SeqCst), 1);
        assert_eq!(fake.open.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn an_exact_request_replaces_a_running_city_lookup() {
        let fake = Arc::new(Fake::new(Behaviour::ExactOnly));
        let l = Arc::new(Locator::new(fake.clone()));
        let city = tokio::spawn({
            let l = l.clone();
            async move { l.locate(false, Duration::ZERO).await }
        });
        tokio::time::sleep(Duration::from_secs(2)).await;
        let began = Instant::now();
        assert_eq!(l.locate(true, Duration::ZERO).await.unwrap().accuracy, 5.0);
        assert_eq!(city.await.unwrap().unwrap().accuracy, 5.0);
        assert!(began.elapsed() < Duration::from_secs(1));
        settle().await;
        assert_eq!(fake.created.load(Ordering::SeqCst), 2);
        assert_eq!(fake.most.load(Ordering::SeqCst), 1);
        assert_eq!(fake.open.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_city_request_joins_a_running_exact_lookup() {
        let fake = Arc::new(Fake::new(Behaviour::AnswerLate));
        let l = Locator::new(fake.clone());
        let (exact, city) = tokio::join!(l.locate(true, Duration::ZERO), l.locate(false, Duration::ZERO));
        assert_eq!(exact.unwrap().accuracy, 5.0);
        assert_eq!(city.unwrap().accuracy, 5.0);
        assert_eq!(fake.created.load(Ordering::SeqCst), 1);
    }
}
