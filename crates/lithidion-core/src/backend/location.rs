//! The device's location through the location portal, shared by weather and watch app scripts.
//!
//! The portal keeps a session open until it is closed, and ashpd does not close one on drop, so
//! each session runs in a task of its own that always closes it. One session is open at a time:
//! requests share it, recent fixes and failures are reused, and apps that follow the location
//! share one session that stays open while any of them does. Some portal versions never release a
//! closed session, so every session opened slows the portal down until it restarts.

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
const FRESH: Duration = Duration::from_secs(300);
/// Seconds between updates for followers. One-off lookups ask for every update, since the portal
/// may hold back even the first fix for this long.
const FOLLOW_EVERY: u32 = 60;
/// A city request answered by an exact fix gets it rounded to two decimal places, about this.
const CITY_ACCURACY: f64 = 1000.0;
/// A failure is given again for this long instead of asking the portal.
const BACKOFF: Duration = Duration::from_secs(30);
/// How long a session that arrives late is still waited for, to close it.
const LATE: Duration = Duration::from_secs(600);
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
    /// `every` is the most often, in seconds, that fixes are sent; 0 for every one.
    fn create(&self, exact: bool, every: u32) -> impl Future<Output = Result<Self::Session>> + Send;
    fn id(session: &Self::Session) -> String;
    /// Every fix sent on the connection, for any session.
    fn updates(&self, session: &Self::Session) -> impl Future<Output = Result<BoxStream<'static, Located>>> + Send;
    fn start(&self, session: &Self::Session) -> impl Future<Output = Result<()>> + Send;
    fn close(&self, session: Self::Session) -> impl Future<Output = ()> + Send;
}

/// One session from creation to close, or until `stop`, which gives `None`.
async fn session<P: Portal>(portal: &Arc<P>, exact: bool, stop: impl Future<Output = ()>) -> Result<Option<Fix>> {
    let session = create(portal, exact, 0).await?;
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

/// A new session, given up on after `CALL`. The portal can still make it after that, so the
/// creation carries on and closes whatever arrives late.
async fn create<P: Portal>(portal: &Arc<P>, exact: bool, every: u32) -> Result<P::Session> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let p = portal.clone();
    tokio::spawn(async move {
        let Ok(made) = tokio::time::timeout(LATE, p.create(exact, every)).await else { return };
        if let Err(Ok(late)) = tx.send(made) {
            tracing::info!("closing a location session that arrived after its lookup gave up");
            let _ = tokio::time::timeout(LATE, p.close(late)).await;
        }
    });
    match tokio::time::timeout(CALL, rx).await {
        Ok(Ok(made)) => made,
        Ok(Err(_)) => Err(anyhow!("the location lookup stopped")),
        Err(_) => Err(anyhow!("the location portal did not answer")),
    }
}

async fn bounded<T>(limit: Duration, call: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(limit, call).await.map_err(|_| anyhow!("the location portal did not answer"))?
}

/// An exact session for followers, open until `stop`, giving each fix to `found`.
async fn follow_session<P: Portal>(portal: &Arc<P>, stop: impl Future<Output = ()>, found: impl Fn(Fix)) -> Result<()> {
    let session = create(portal, true, FOLLOW_EVERY).await?;
    let id = P::id(&session);
    let run = async {
        let mut updates = bounded(CALL, portal.updates(&session)).await?;
        bounded(START, portal.start(&session)).await.context("location was not allowed")?;
        while let Some(u) = updates.next().await {
            if u.session == id {
                found(u.fix);
            }
        }
        Err(anyhow!("the location portal stopped sending the location"))
    };
    let result = tokio::select! {
        r = run => r,
        _ = stop => Ok(()),
    };
    if tokio::time::timeout(CALL, portal.close(session)).await.is_err() {
        tracing::info!("location session close did not answer");
    }
    result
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

type Update = Result<Fix, String>;

struct Following {
    followers: std::collections::HashSet<u64>,
    updates: tokio::sync::broadcast::Sender<Update>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
}

#[derive(Default)]
struct State {
    /// One-off lookups, by accuracy (`true` for exact).
    pending: HashMap<bool, Lookup>,
    fixes: HashMap<bool, (Instant, Fix)>,
    failures: HashMap<bool, (Instant, String)>,
    next: u64,
    following: Option<Following>,
    /// Ends once the last followers' session has closed.
    followed: Option<Closed>,
}

impl State {
    fn recent(&self, exact: bool, max_age: Duration) -> Option<Fix> {
        let usable = if exact { &[true][..] } else { &[false, true][..] };
        usable
            .iter()
            .filter_map(|a| self.fixes.get(a))
            .filter(|(at, _)| at.elapsed() <= max_age)
            .min_by_key(|(at, _)| at.elapsed())
            .map(|(_, f)| f.clone())
    }
}

/// The next fix the followers' session sends, or its failure.
async fn next_update(updates: &mut tokio::sync::broadcast::Receiver<Update>) -> Update {
    loop {
        match updates.recv().await {
            Ok(u) => return u,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return Err("the location is no longer followed".into()),
        }
    }
}

fn for_city(exact: bool, fix: Fix) -> Fix {
    if exact {
        fix
    } else {
        rounded(fix)
    }
}

/// A fix no more exact than the city.
pub fn rounded(fix: Fix) -> Fix {
    if fix.accuracy >= CITY_ACCURACY {
        return fix;
    }
    let round = |d: f64| (d * 100.0).round() / 100.0;
    Fix { latitude: round(fix.latitude), longitude: round(fix.longitude), accuracy: CITY_ACCURACY, ..fix }
}

pub struct Locator<P: Portal> {
    portal: Arc<P>,
    state: Arc<Mutex<State>>,
}

impl<P: Portal> Locator<P> {
    pub fn new(portal: P) -> Locator<P> {
        Locator { portal: Arc::new(portal), state: Arc::default() }
    }

    /// A fix to the street when `exact`, else to the city, no older than `max_age` or five minutes,
    /// whichever is longer.
    pub async fn locate(&self, exact: bool, max_age: Duration) -> Result<Fix> {
        self.lookup(exact, max_age).await.map(|f| for_city(exact, f))
    }

    async fn lookup(&self, exact: bool, max_age: Duration) -> Result<Fix> {
        let pending: BoxFuture<'static, Update> = {
            let mut s = self.state.lock().expect("not poisoned");
            // An exact fix also answers a request for the city, never the other way round.
            if let Some(fix) = s.recent(exact, max_age.max(FRESH)) {
                return Ok(fix);
            }
            if let Some(f) = &s.following {
                let mut updates = f.updates.subscribe();
                async move {
                    tokio::time::timeout(WAIT, next_update(&mut updates))
                        .await
                        .unwrap_or_else(|_| Err("the location did not arrive".into()))
                }
                .boxed()
            } else {
                if let Some((at, e)) = s.failures.get(&exact) {
                    if at.elapsed() < BACKOFF {
                        return Err(anyhow!(e.clone()));
                    }
                }
                // One lookup at a time: portal sessions may share a GeoClue client, which then
                // keeps the accuracy it was started with, and closing one could stop the others.
                if let Some(l) = s.pending.get(&true) {
                    l.pending.clone().boxed()
                } else if let Some(l) = s.pending.get_mut(&false) {
                    if exact {
                        if let Some(give_way) = l.give_way.take() {
                            let _ = give_way.send(());
                        }
                        let after = l.closed.clone();
                        begin(&self.portal, &self.state, &mut s, true, Some(after)).boxed()
                    } else {
                        l.pending.clone().boxed()
                    }
                } else {
                    begin(&self.portal, &self.state, &mut s, exact, None).boxed()
                }
            }
        };
        pending.await.map_err(|e| anyhow!(e))
    }

    /// Follows the location until the follower is dropped. The first update may be a recent fix.
    pub fn follow(&self) -> Follower {
        let mut s = self.state.lock().expect("not poisoned");
        s.next += 1;
        let id = s.next;
        let recent = s.recent(true, FRESH);
        if s.following.is_none() {
            start_following(&self.portal, &self.state, &mut s);
        }
        let f = s.following.as_mut().expect("just started");
        f.followers.insert(id);
        Follower { id, recent, updates: f.updates.subscribe(), state: self.state.clone() }
    }
}

pub struct Follower {
    id: u64,
    recent: Option<Fix>,
    updates: tokio::sync::broadcast::Receiver<Update>,
    state: Arc<Mutex<State>>,
}

impl Follower {
    /// The next fix, exact; a failure is followed by a new attempt after a while.
    pub async fn next(&mut self) -> Result<Fix> {
        if let Some(fix) = self.recent.take() {
            return Ok(fix);
        }
        next_update(&mut self.updates).await.map_err(|e| anyhow!(e))
    }
}

impl Drop for Follower {
    fn drop(&mut self) {
        let mut s = self.state.lock().expect("not poisoned");
        let Some(f) = s.following.as_mut() else { return };
        f.followers.remove(&self.id);
        if f.followers.is_empty() {
            if let Some(stop) = s.following.take().and_then(|f| f.stop) {
                let _ = stop.send(());
            }
        }
    }
}

/// Opens the followers' session once every one-off lookup, and any earlier followers' session, has
/// closed, and reopens it after a failure until stopped.
fn start_following<P: Portal>(portal: &Arc<P>, state: &Arc<Mutex<State>>, s: &mut State) {
    let mut before: Vec<Closed> = s.followed.iter().cloned().collect();
    for l in s.pending.values_mut() {
        if let Some(give_way) = l.give_way.take() {
            let _ = give_way.send(());
        }
        before.push(l.closed.clone());
    }
    let (updates, _) = tokio::sync::broadcast::channel(16);
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let (closed_tx, closed_rx) = tokio::sync::oneshot::channel::<()>();
    s.following = Some(Following { followers: Default::default(), updates: updates.clone(), stop: Some(stop) });
    s.followed = Some(closed_rx.map(|_| ()).boxed().shared());
    let (portal, state) = (portal.clone(), state.clone());
    tokio::spawn(async move {
        let stopped = stopped.map(|_| ()).shared();
        // The session's own close has to run, so stopping is only raced while no session is open.
        let waited = tokio::select! {
            _ = futures::future::join_all(before) => true,
            _ = stopped.clone() => false,
        };
        if waited {
            if let Some(fix) = state.lock().expect("not poisoned").recent(true, FRESH) {
                let _ = updates.send(Ok(fix));
            }
            loop {
                let found = |fix: Fix| {
                    let mut s = state.lock().expect("not poisoned");
                    s.fixes.insert(true, (Instant::now(), fix.clone()));
                    let _ = updates.send(Ok(fix));
                };
                let result = follow_session(&portal, stopped.clone(), found).await;
                if stopped.peek().is_some() {
                    break;
                }
                if let Err(e) = result {
                    tracing::info!(error = format!("{e:#}"), "the location could not be followed");
                    let _ = updates.send(Err(format!("{e:#}")));
                }
                tokio::select! {
                    _ = tokio::time::sleep(BACKOFF) => {}
                    _ = stopped.clone() => break,
                }
            }
        }
        let _ = closed_tx.send(());
    });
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
        let found = session(&portal, exact, stop).await;
        let _ = closed_tx.send(());
        let result = match found {
            Ok(Some(fix)) => Ok(fix),
            Err(e) => Err(format!("{e:#}")),
            Ok(None) => {
                let left = WAIT.saturating_sub(began.elapsed());
                let exact_lookup = {
                    let mut s = state.lock().expect("not poisoned");
                    match (&s.following, s.pending.get(&true)) {
                        (Some(f), _) => {
                            let mut updates = f.updates.subscribe();
                            async move { next_update(&mut updates).await }.boxed()
                        }
                        (None, Some(l)) => l.pending.clone().boxed(),
                        (None, None) => begin(&portal, &state, &mut s, true, None).boxed(),
                    }
                };
                tokio::time::timeout(left, exact_lookup).await.unwrap_or_else(|_| Err("the location did not arrive".to_string()))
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

    async fn create(&self, exact: bool, every: u32) -> Result<AshpdSession> {
        use ashpd::desktop::location::{Accuracy, CreateSessionOptions, LocationProxy};
        let proxy = LocationProxy::new().await.context("the location portal is not available")?;
        let accuracy = if exact { Accuracy::Exact } else { Accuracy::City };
        let options = CreateSessionOptions::default().set_accuracy(accuracy).set_time_threshold(every);
        let session = proxy.create_session(options).await?;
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
        /// Sessions are made 20 s after they are asked for.
        SlowCreate,
        /// The portal never answers the start.
        Hang,
        /// Answers a moment later, first for another session.
        AnswerLate,
        /// Answers exact sessions only, as GPS alone would.
        ExactOnly,
        /// A fix after a second, then every ten seconds.
        Stream,
    }

    struct Fake {
        behaviour: Mutex<Behaviour>,
        open: Arc<AtomicUsize>,
        /// The most sessions open at once.
        most: AtomicUsize,
        created: AtomicUsize,
        /// Each session's time threshold.
        every: Mutex<Vec<u32>>,
        sent: broadcast::Sender<(String, bool)>,
    }

    impl Fake {
        fn new(behaviour: Behaviour) -> Fake {
            Fake {
                behaviour: Mutex::new(behaviour),
                open: Arc::default(),
                most: AtomicUsize::new(0),
                created: AtomicUsize::new(0),
                every: Mutex::default(),
                sent: broadcast::channel(16).0,
            }
        }
    }

    fn fix(exact: bool) -> Fix {
        Fix { latitude: 1.0, longitude: 2.0, accuracy: if exact { 5.0 } else { 5000.0 }, description: None, timestamp: 0 }
    }

    impl Portal for Arc<Fake> {
        type Session = (String, bool);

        async fn create(&self, exact: bool, every: u32) -> Result<(String, bool)> {
            self.every.lock().unwrap().push(every);
            if matches!(*self.behaviour.lock().unwrap(), Behaviour::SlowCreate) {
                tokio::time::sleep(Duration::from_secs(20)).await;
            }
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
                Behaviour::Answer | Behaviour::SlowCreate => {
                    let _ = self.sent.send(s.clone());
                    Ok(())
                }
                Behaviour::Stream => {
                    let (sent, s) = (self.sent.clone(), s.clone());
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        for _ in 0..100 {
                            let _ = sent.send(s.clone());
                            tokio::time::sleep(Duration::from_secs(10)).await;
                        }
                    });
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
        assert_eq!(l.locate(false, Duration::ZERO).await.unwrap().accuracy, CITY_ACCURACY);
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
        assert_eq!(l.locate(false, Duration::ZERO).await.unwrap().accuracy, CITY_ACCURACY);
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
        assert_eq!(city.await.unwrap().unwrap().accuracy, CITY_ACCURACY);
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
        assert_eq!(city.unwrap().accuracy, CITY_ACCURACY);
        assert_eq!(fake.created.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn followers_share_one_session_that_closes_after_the_last() {
        let fake = Arc::new(Fake::new(Behaviour::Stream));
        let l = Locator::new(fake.clone());
        let mut a = l.follow();
        let mut b = l.follow();
        assert_eq!(a.next().await.unwrap().accuracy, 5.0);
        assert_eq!(b.next().await.unwrap().accuracy, 5.0);
        a.next().await.unwrap();
        assert_eq!(fake.created.load(Ordering::SeqCst), 1);
        assert_eq!(*fake.every.lock().unwrap(), vec![FOLLOW_EVERY]);
        drop(a);
        settle().await;
        assert_eq!(fake.open.load(Ordering::SeqCst), 1);
        drop(b);
        settle().await;
        assert_eq!(fake.open.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn lookups_while_following_open_no_session() {
        let fake = Arc::new(Fake::new(Behaviour::Stream));
        let l = Locator::new(fake.clone());
        let mut f = l.follow();
        f.next().await.unwrap();
        // The followed fix answers, rounded for the city.
        assert_eq!(l.locate(false, Duration::ZERO).await.unwrap().accuracy, CITY_ACCURACY);
        tokio::time::sleep(FRESH + Duration::from_secs(1)).await;
        assert_eq!(l.locate(true, Duration::ZERO).await.unwrap().accuracy, 5.0);
        assert_eq!(fake.created.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn following_waits_for_a_city_lookup_to_close() {
        let fake = Arc::new(Fake::new(Behaviour::ExactOnly));
        let l = Arc::new(Locator::new(fake.clone()));
        let city = tokio::spawn({
            let l = l.clone();
            async move { l.locate(false, Duration::ZERO).await }
        });
        tokio::time::sleep(Duration::from_secs(2)).await;
        *fake.behaviour.lock().unwrap() = Behaviour::Stream;
        let mut f = l.follow();
        assert_eq!(f.next().await.unwrap().accuracy, 5.0);
        // The city request is answered by the followers' fix, rounded.
        assert_eq!(city.await.unwrap().unwrap().accuracy, CITY_ACCURACY);
        assert_eq!(fake.most.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn one_off_lookups_ask_for_every_update() {
        let fake = Arc::new(Fake::new(Behaviour::Answer));
        let l = Locator::new(fake.clone());
        l.locate(true, Duration::ZERO).await.unwrap();
        assert_eq!(*fake.every.lock().unwrap(), vec![0]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_session_made_after_the_lookup_gave_up_is_closed() {
        let fake = Arc::new(Fake::new(Behaviour::SlowCreate));
        let l = Locator::new(fake.clone());
        assert!(l.locate(true, Duration::ZERO).await.is_err());
        tokio::time::sleep(Duration::from_secs(30)).await;
        settle().await;
        assert_eq!(fake.created.load(Ordering::SeqCst), 1);
        assert_eq!(fake.open.load(Ordering::SeqCst), 0);
    }
}
