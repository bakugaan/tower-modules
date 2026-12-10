//! The lab worker: one background task that feeds ComfyUI exactly one job at a time.
//!
//! Plan step 5 (chunk C3): the loop hands the GPU over from the local chat model (gate
//! `POST /_gate/unload`), checks a RAM guard, starts `zwerk-comfyui.service`, uploads the source
//! picture, builds the graph, submits `/prompt`, polls `/history` every second, and copies the output
//! bytes verbatim to `<data>/lab/runs/<run_id>/out.png`. After 15 idle minutes the unit is stopped again.
//!
//! Every side effect (HTTP, systemctl, /proc/meminfo, sleeping) goes through the [`Engine`] trait so
//! the loop logic is unit-testable against a `FakeEngine` over a temp DB. The real implementation is
//! [`LiveEngine`] — loopback only (127.0.0.1), never remote.
//!
//! Measured reality this must survive (2026-11-10): the local model reloads ~10 s after an unload
//! (Hindsight keeps calling it through the gate), and the gate's before_load hook stops the ComfyUI
//! unit — so between unload and /prompt the RAM guard may fire, and mid-job the unit can vanish (→ one
//! re-queue). A finished job's output must be fetched from /view immediately: after /history reports
//! success the unit has only ~6 s left.
//!
//! Cancellation: the HTTP route marks a running row `cancelled` and POSTs /interrupt itself; the
//! worker notices the row left `running` on its next poll and simply moves on without writing done.
//! [`startup_reset`] turns rows a crash left `running` into `error`.
//!
//! Queue mode (`ZWERK_LAB_QUEUE=on`, plan tower-queue step 6): each run is one job at the machine-wide
//! admission daemon `tower-queued` (contract `platform/queue-contract.md`). The worker enqueues the
//! run's needs (gpu0 + ram + lanes `gpu` + `llm`, meta origin `image-lab`), waits for the grant, runs,
//! renews the job while running and reports step-done. The local model is handed off by the daemon: while
//! it is loaded the worker registers a proxy lease for it (holder `model@zwerk-lab`, lane `gpu`, release hook
//! `POST /_gate/unload`, `drop_on_ok`), so the daemon's hook replaces the worker's own up-front unload. The gate's own
//! before_load hook is untouched (step 8). The post-grant RAM guard stays as the net for the model's
//! ~10 s reload window until the model queues itself. Daemon unreachable ⇒ today's path.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::OptionalExtension;
use serde_json::{Value, json};

use tower_core::{Db, now};
use tower_files::Store;

use crate::graph::{Job, build_graph};
use crate::tools::LabBackend;
use crate::{LabEnv, LabInstance};

/// The systemd unit hosting ComfyUI (user unit, managed via `systemctl --user`).
pub const UNIT: &str = "zwerk-comfyui.service";

/// The unit actually driven: [`UNIT`], overridable per instance (`<PREFIX>_LAB_UNIT`) for sandbox tests.
pub fn unit(env: LabEnv) -> String {
    env.var("LAB_UNIT").filter(|s| !s.is_empty()).unwrap_or_else(|| UNIT.into())
}

/// Queue mode switch (`<PREFIX>_LAB_QUEUE=on` in the app's service env).
pub fn queue_on(env: LabEnv) -> bool {
    env.on("LAB_QUEUE")
}

/// Base URL of the queue daemon (`TOWER_QUEUE_URL`, default 127.0.0.1:8799) — shared by every app.
pub fn queue_base() -> String {
    std::env::var("TOWER_QUEUE_URL").unwrap_or_else(|_| tower_queue::DEFAULT_URL.into())
}

/// ComfyUI base (loopback). Overridable per instance (`<PREFIX>_LAB_COMFY`).
pub fn comfy_base(env: LabEnv) -> String {
    env.var("LAB_COMFY").unwrap_or_else(|| "http://127.0.0.1:8188".into())
}

/// Base of the model gate (tw-gate, ADR 0038) in front of the local chat model — the one place that
/// knows which engine runs. Overridable per instance (`<PREFIX>_LAB_GATE`).
pub fn gate_base(env: LabEnv) -> String {
    env.var("LAB_GATE").unwrap_or_else(|| "http://127.0.0.1:8080".into())
}

/// Is the engine feature switched on for this instance? (`<PREFIX>_LAB=on` in the app's service env.)
pub fn enabled(env: LabEnv) -> bool {
    env.on("LAB")
}

/// All loop timings in one place. Production = [`Config::live`]; tests use millisecond values so the
/// whole state machine runs in well under a second.
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// How often the worker polls the DB for the next pending row.
    pub poll: Duration,
    /// How often /history is polled while a job runs (1 s: if the unit dies right after the job
    /// finished, the gate's before_load hook only leaves ~6 s to fetch the output from /view).
    pub history_poll: Duration,
    /// Hard wall-clock limit from POST /prompt to a settled /history.
    pub job_timeout: Duration,
    /// Max wait for the ComfyUI unit to answer /system_stats after unit_start.
    pub unit_wait: Duration,
    /// Stop the unit after this much idleness.
    pub idle_stop: Duration,
    /// Wait after a 409 before the row is eligible again (kept in memory, see `backoff`).
    pub retry_backoff: Duration,
    /// MemAvailable checks (each except the first preceded by a re-unload) before the row errors.
    pub max_ram_retries: u32,
    /// MemAvailable floor in GB.
    pub min_ram_gb: f64,
    /// Queue mode: admission through tower-queued instead of the own model unload.
    pub queue: bool,
    /// One long-poll at the daemon (`/jobs/{id}/wait` timeout); cancel/heartbeat are checked between.
    pub queue_wait: Duration,
    /// Give up waiting for a grant after this long (row errors).
    pub queue_max_wait: Duration,
    /// Renew interval of a running job (and of the model proxy lease while waiting).
    pub queue_renew: Duration,
    /// Running-step TTL sent with the job; renewals keep it alive.
    pub queue_ttl_s: u64,
    /// This instance's env switches (ADR 0026 §5) — read once here, carried through the loop.
    pub env: LabEnv,
}

impl Config {
    pub fn live(env: LabEnv) -> Self {
        Config {
            poll: Duration::from_secs(2),
            history_poll: Duration::from_secs(1),
            job_timeout: Duration::from_secs(300),
            unit_wait: Duration::from_secs(120),
            idle_stop: Duration::from_secs(15 * 60),
            retry_backoff: Duration::from_secs(30),
            max_ram_retries: 3,
            // sandbox tests only: <PREFIX>_LAB_MIN_RAM_GB (the live value is 36)
            min_ram_gb: env.var("LAB_MIN_RAM_GB").and_then(|v| v.parse().ok()).unwrap_or(36.0),
            queue: queue_on(env),
            queue_wait: Duration::from_secs(5),
            queue_max_wait: Duration::from_secs(30 * 60),
            queue_renew: Duration::from_secs(20),
            queue_ttl_s: 120,
            env,
        }
    }
}

// ── queue mode (tower-queued) ─────────────────────────────────────────────────────────────────────

/// gpu0 claim of a cold run: Klein peaks at ~15.8 GB VRAM; with the daemon's 512 MiB margin a claim
/// above ~15.6 GiB would never pass the reality check on the 16303 MiB card.
pub const NEED_GPU0_MIB: u64 = 14_000;
/// ram claim: 32 GiB + the daemon's 4 GiB ram margin = today's 36 GB MemAvailable guard.
pub const NEED_RAM_MIB: u64 = 32_768;
/// The GPU lock (queue lane, `resources.toml`): held by whoever has weights in VRAM — the loaded local chat
/// model (its lease) or a running Image Lab step.
pub const LANE: &str = "gpu";
/// The local chat model's turn lock (ADR 0038): a model session holds it while it works, so a run waits for
/// the session's hold to end instead of unloading the model in the middle of it.
pub const MODEL_LANE: &str = "llm";
/// `meta.origin` of the worker's queue items (the Jobs table's Origin column).
pub const ORIGIN: &str = "image-lab";
/// Holder name of the proxy lease the worker registers for an already loaded local model.
pub const MODEL_HOLDER: &str = "model@zwerk-lab";

/// The run's step needs: lanes `gpu` + `llm`. A warm engine (unit already up) claims only the lanes:
/// its VRAM/RAM are already in use, and nvidia-smi cannot tell whose, so a device claim would never pass
/// the reality check.
pub fn job_needs(warm: bool) -> tower_queue::Needs {
    let mut n = tower_queue::Needs { lanes: vec![LANE.into(), MODEL_LANE.into()], ..Default::default() };
    if !warm {
        n.devices.insert("gpu0".into(), NEED_GPU0_MIB);
        n.devices.insert("ram".into(), NEED_RAM_MIB);
    }
    n
}

/// A held grant: the queue job id plus the renew heartbeat (aborted at report time).
pub struct Ticket {
    pub job: u64,
    pub renew: Option<tokio::task::JoinHandle<()>>,
}

/// Outcome of asking the daemon for admission.
pub enum Admit {
    /// run now; report through [`Engine::queue_done`].
    Granted(Ticket),
    /// daemon unreachable / refused: behave exactly as before the queue (own unload + RAM guard).
    Fallback(String),
    /// the row left `running` while waiting (cancelled by the user).
    Cancelled,
    /// The gate answered the release hook with 503 (the unload failed).
    Hung,
    /// no grant (timeout, job failed at the daemon) — the row errors with this text.
    Failed(String),
}

/// What the run reports back as step-done.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    Error(String),
    Cancelled,
}

/// A queue call that did not work: `Unreachable` = daemon down (fallback rule), `Refused` = it answered
/// with an error (unknown lane, wrong state …).
#[derive(Clone, Debug)]
pub enum QErr {
    Unreachable(String),
    Refused(String),
}

impl std::fmt::Display for QErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            QErr::Unreachable(e) => write!(f, "Warteschlange nicht erreichbar: {e}"),
            QErr::Refused(e) => write!(f, "Warteschlange: {e}"),
        }
    }
}

impl From<tower_queue::http_client::ClientError> for QErr {
    fn from(e: tower_queue::http_client::ClientError) -> Self {
        match e {
            tower_queue::http_client::ClientError::Unreachable(m) => QErr::Unreachable(m),
            other => QErr::Refused(other.to_string()),
        }
    }
}

type QRes<T> = Result<T, QErr>;

fn unreachable_q<T: Send + 'static>() -> DynFuture<QRes<T>> {
    Box::pin(async { Err(QErr::Unreachable("no queue in this engine".into())) })
}

/// Best-effort release of the model proxy lease (it may already be dropped by its hook).
async fn drop_lease(engine: &Arc<dyn Engine>, lease: Option<u64>) {
    if let Some(l) = lease {
        let _ = engine.q_release(l).await;
    }
}

/// The proxy lease for a loaded local model: lane `gpu`, hook = gate /_gate/unload (drops on 2xx).
/// Priority 1 puts it ahead of the waiting run, so a re-armed lease (model reloaded while the run still
/// waits) is admitted at once and its hook fires for the run again. It claims no device: the model's memory is real
/// usage the daemon already sees via nvidia-smi / MemAvailable.
pub fn model_lease(ttl_s: u64, env: LabEnv) -> tower_queue::NewLease {
    tower_queue::NewLease {
        holder: MODEL_HOLDER.into(),
        needs: tower_queue::Needs { lanes: vec![LANE.into()], ..Default::default() },
        ttl_s: Some(ttl_s),
        // wait=100 stays under the daemon's 120 s hook timeout
        hook: Some(tower_queue::Hook { url: format!("{}/_gate/unload?wait=100", gate_base(env)), method: "POST".into(), body: Some(json!({})), drop_on_ok: true }),
        priority: 1,
        wait_s: None,
        // the Jobs table: where it came from and what it stands for
        meta: Some(json!({ "origin": ORIGIN, "title": "local LLM loaded (Image Lab proxy lease)" })),
    }
}

/// Queue admission for one run: proxy lease for a loaded local model (its hook = gate /_gate/unload),
/// enqueue, long-poll for the grant while checking cancel + heartbeat, renew the lease while waiting,
/// re-arm the lease when the model reloads before the grant.
async fn admit(db: &Arc<Db>, engine: &Arc<dyn Engine>, cfg: &Config, id: i64, warm: bool) -> Admit {
    use tower_queue::{NewJob, State};
    let mut lease = None;
    if engine.model_loaded().await {
        match engine.q_acquire(model_lease(cfg.queue_ttl_s, cfg.env)).await {
            Ok(it) => lease = Some(it.id),
            Err(e) => return Admit::Fallback(format!("Modell-Lease: {e}")),
        }
    }
    let job = NewJob { name: format!("Image Lab Lauf {id}"), holder: Some(crate::ACTOR.into()), priority: 0, steps: vec![job_needs(warm)], ttl_s: Some(cfg.queue_ttl_s), meta: Some(json!({ "origin": ORIGIN })) };
    let job_id = match engine.q_enqueue(job).await {
        Ok(it) => it.id,
        Err(e) => {
            drop_lease(engine, lease).await;
            return Admit::Fallback(e.to_string());
        }
    };
    tracing::info!("lab run {id}: Warteschlangen-Job {job_id} (warm={warm}, model_lease={lease:?})");
    set_phase(db, engine.as_ref(), id, "wartet auf GPU-Freigabe").await;
    let started = Instant::now();
    loop {
        if run_status(db, id).as_deref() != Some("running") {
            let _ = engine.q_cancel(job_id).await;
            drop_lease(engine, lease).await;
            return Admit::Cancelled;
        }
        let _ = crate::runs::heartbeat(db);
        match engine.q_wait(job_id, cfg.queue_wait.as_secs().max(1)).await {
            Ok(w) if w.grant.is_some() => {
                tracing::info!("lab run {id}: Freigabe für Job {job_id} nach {} s", started.elapsed().as_secs());
                let (eng, every) = (engine.clone(), cfg.queue_renew);
                let renew = tokio::spawn(async move {
                    loop {
                        eng.sleep(every).await;
                        if let Err(QErr::Refused(e)) = eng.q_renew(job_id).await {
                            tracing::warn!("lab: Job {job_id} renew abgelehnt: {e}");
                            break;
                        }
                    }
                });
                return Admit::Granted(Ticket { job: job_id, renew: Some(renew) });
            }
            Ok(w) if w.item.state.is_terminal() => {
                drop_lease(engine, lease).await;
                return Admit::Failed(format!("Warteschlange: Job {job_id} {} ({})", w.item.state.as_str(), w.item.reason.unwrap_or_default()));
            }
            Ok(_) => {}
            Err(e) => {
                // daemon gone (or forgot the job) mid-wait: fall back to today's path
                let _ = engine.q_cancel(job_id).await;
                drop_lease(engine, lease).await;
                return Admit::Fallback(e.to_string());
            }
        }
        let mut lease_live = false;
        if let Some(l) = lease {
            if let Ok(it) = engine.q_get(l).await {
                if !it.state.is_terminal() {
                    lease_live = true;
                    let _ = engine.q_lease_renew(l).await;
                }
                if it.state == State::Running {
                    match it.hook_error.as_deref() {
                        Some(e) if e.contains("HTTP 503") => {
                            let _ = engine.q_cancel(job_id).await;
                            drop_lease(engine, lease).await;
                            return Admit::Hung;
                        }
                        Some(_) if run_phase(db, id).as_deref() != Some("Chat-Modell antwortet noch") => {
                            set_phase(db, engine.as_ref(), id, "Chat-Modell antwortet noch").await;
                        }
                        _ => {}
                    }
                }
            }
        }
        // Model reloaded (Hindsight, ~10 s after an unload) while the run still waits: re-arm the hook.
        if !lease_live && engine.model_loaded().await {
            if let Ok(it) = engine.q_acquire(model_lease(cfg.queue_ttl_s, cfg.env)).await {
                tracing::info!("lab run {id}: Chat-Modell wieder geladen — Modell-Lease {} neu", it.id);
                lease = Some(it.id);
            }
        }
        if started.elapsed() >= cfg.queue_max_wait {
            let _ = engine.q_cancel(job_id).await;
            drop_lease(engine, lease).await;
            return Admit::Failed(format!("keine GPU-Freigabe nach {} min", cfg.queue_max_wait.as_secs() / 60));
        }
    }
}

/// Report the finished attempt to the daemon: the row's final status decides step-done / cancel.
async fn report(db: &Db, engine: &Arc<dyn Engine>, id: i64, t: Ticket) {
    if let Some(h) = t.renew {
        h.abort();
    }
    let outcome = match run_status(db, id).as_deref() {
        Some("done") => Outcome::Ok,
        Some("cancelled") => Outcome::Cancelled,
        Some("pending") => Outcome::Error(format!("neuer Versuch: {}", run_phase(db, id).unwrap_or_default())),
        _ => Outcome::Error(
            db.read(|c| Ok(c.query_row("SELECT error FROM lab_runs WHERE run_id = ?", [id], |r| r.get::<_, Option<String>>(0)).optional()?))
                .ok()
                .flatten()
                .flatten()
                .unwrap_or_else(|| "Fehler".into()),
        ),
    };
    let res = match &outcome {
        Outcome::Ok => engine.q_done(t.job, true, None).await,
        Outcome::Error(e) => engine.q_done(t.job, false, Some(clip400(e))).await,
        Outcome::Cancelled => engine.q_cancel(t.job).await,
    };
    match res {
        Ok(_) => tracing::info!("lab run {id}: Job {} gemeldet ({outcome:?})", t.job),
        Err(e) => tracing::warn!("lab run {id}: Job {} melden: {e}", t.job),
    }
}

/// One pending row as the loop needs it.
#[derive(Debug, Clone)]
struct RunRow {
    run_id: i64,
    tool: String,
    params_json: String,
    source_sha: String,
    attempts: i64,
}

fn pick_pending(db: &Db, backoff: &HashMap<i64, Instant>) -> anyhow::Result<Option<RunRow>> {
    let rows: Vec<RunRow> = db.read(|c| {
        let mut s = c.prepare(
            "SELECT run_id, tool, params_json, source_sha, attempts FROM lab_runs WHERE status = 'pending' ORDER BY run_id ASC LIMIT 5",
        )?;
        let rows = s
            .query_map([], |r| {
                Ok(RunRow {
                    run_id: r.get(0)?,
                    tool: r.get(1)?,
                    params_json: r.get(2)?,
                    source_sha: r.get(3)?,
                    attempts: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })?;
    Ok(rows.into_iter().find(|r| backoff.get(&r.run_id).is_none_or(|t| Instant::now() >= *t)))
}

// ── state-machine helpers over the DB (phase transitions, one tracing line each) ───────────────────

/// Phase write + one engine yield: the fake's sleep drains its queued thread jobs, so a
/// state-observer between phases can actually see each phase (and LiveEngine's sleep(ZERO) is free).
async fn set_phase(db: &Db, eng: &dyn Engine, id: i64, phase: &str) {
    match db.write(|c| Ok(c.execute("UPDATE lab_runs SET phase = ? WHERE run_id = ?", rusqlite::params![phase, id])?)) {
        Ok(_) => tracing::info!("lab run {id}: phase {phase}"),
        Err(e) => tracing::warn!("lab worker {id}: phase '{phase}': {e:#}"),
    }
    eng.sleep(Duration::ZERO).await;
}

async fn mark_running(db: &Db, eng: &dyn Engine, id: i64, phase: &str) {
    match db.write(|c| Ok(c.execute("UPDATE lab_runs SET status = 'running', phase = ?, started_at = ? WHERE run_id = ?", rusqlite::params![phase, now(), id])?)) {
        Ok(_) => tracing::info!("lab run {id}: running — {phase}"),
        Err(e) => tracing::warn!("lab worker {id}: mark running: {e:#}"),
    }
    eng.sleep(Duration::ZERO).await;
}

/// Failure with no retry. The last phase stays; the row records when it died.
fn fail(db: &Db, id: i64, error: &str) {
    tracing::warn!("lab run {id}: error — {error}");
    if let Err(e) = db.write(|c| Ok(c.execute("UPDATE lab_runs SET status = 'error', error = ?, finished_at = ? WHERE run_id = ?", rusqlite::params![error, now(), id])?)) {
        tracing::warn!("lab worker {id}: fail: {e:#}");
    }
}

/// Re-queue the row for one fresh attempt (engine vanished / CUDA OOM). `attempts` counts retries,
/// so at most one per run; the second failure of any kind goes to [`fail`].
fn requeue(db: &Db, id: i64, attempts: i64, reason: &str) {
    if attempts < 1 {
        tracing::info!("lab run {id}: {reason} — neuer Versuch");
        if let Err(e) = db.write(|c| {
            Ok(c.execute(
                "UPDATE lab_runs SET status = 'pending', attempts = attempts + 1, phase = 'Engine wurde beendet – neuer Versuch', started_at = NULL, comfy_prompt_id = NULL WHERE run_id = ?",
                [id],
            )?)
        }) {
            tracing::warn!("lab worker {id}: requeue: {e:#}");
        }
    } else {
        fail(db, id, reason);
    }
}

fn run_status(db: &Db, id: i64) -> Option<String> {
    db.read(|c| Ok(c.query_row("SELECT status FROM lab_runs WHERE run_id = ?", [id], |r| r.get::<_, String>(0)).optional()?))
        .ok()
        .flatten()
}

fn run_phase(db: &Db, id: i64) -> Option<String> {
    db.read(|c| Ok(c.query_row("SELECT phase FROM lab_runs WHERE run_id = ?", [id], |r| r.get::<_, Option<String>>(0)).optional()?))
        .ok()
        .flatten()
        .flatten()
}

/// Rows a crashed zwerk left `running` become `error` — always at startup, regardless of ZWERK_LAB.
pub fn startup_reset(db: &Db) -> anyhow::Result<()> {
    let n = db.write(|c| {
        Ok(c.execute(
            "UPDATE lab_runs SET status = 'error', error = 'zwerk neu gestartet', finished_at = ? WHERE status = 'running'",
            [now()],
        )?)
    })?;
    if n > 0 {
        tracing::info!("lab: {n} Lauf/Läufe als 'zwerk neu gestartet' fehlerhaft gesetzt");
    }
    Ok(())
}

// ── the Engine seam ────────────────────────────────────────────────────────────────────────────────

type DynFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// Outcome of asking the gate to unload the local model off the GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unload {
    /// 200, 501 (no unload method configured), an unreachable gate (cards free), or an unexpected
    /// status: proceed.
    Go,
    /// 409: a chat request is still being answered — row back to pending, retry after a back-off.
    Busy,
    /// 503: the unload itself failed (the model hangs); the row errors.
    Hung,
}

/// One settled /history answer for our prompt id.
#[derive(Clone, Debug)]
pub struct HistoryOk {
    pub success: bool,
    /// Exception texts (exception_message + exception_type), empty when successful.
    pub errors: Vec<String>,
    /// First output node with an image → (filename, subfolder, type).
    pub image: Option<(String, String, String)>,
}

/// Every side effect the loop performs, so tests drive the state machine with a fake.
pub trait Engine: Send + Sync {
    fn model_unload(&self) -> DynFuture<Unload>;
    /// MemAvailable from /proc/meminfo, GB.
    fn mem_available_gb(&self) -> DynFuture<f64>;
    fn unit_start(&self) -> DynFuture<()>;
    fn unit_active(&self) -> DynFuture<bool>;
    fn unit_stop(&self) -> DynFuture<()>;
    /// Does GET /system_stats answer at all (unit up and ComfyUI listening)?
    fn comfy_up(&self) -> DynFuture<bool>;
    /// POST /upload/image; returns the LoadImage name to reference in the graph.
    fn upload_image(&self, name: String, bytes: Vec<u8>) -> DynFuture<anyhow::Result<String>>;
    /// POST /prompt; Ok(prompt_id). A bad graph is an Err carrying ComfyUI's (≤400 char) JSON body.
    fn queue_prompt(&self, graph: Value) -> DynFuture<anyhow::Result<String>>;
    /// None = /history still empty (job running); Err = transport failure (unit vanished?).
    fn history(&self, prompt_id: String) -> DynFuture<anyhow::Result<Option<HistoryOk>>>;
    /// GET /view → image bytes.
    fn view(&self, filename: String, subfolder: String, kind: String) -> DynFuture<anyhow::Result<Vec<u8>>>;
    fn interrupt(&self) -> DynFuture<()>;
    fn sleep(&self, d: Duration) -> DynFuture<()>;

    // queue mode — defaults = "no daemon", so an engine without a queue takes today's path.
    /// Is the local model up and loaded (gate GET /_gate/health → loaded)?
    fn model_loaded(&self) -> DynFuture<bool> {
        Box::pin(async { false })
    }
    fn q_enqueue(&self, _j: tower_queue::NewJob) -> DynFuture<QRes<tower_queue::Item>> {
        unreachable_q()
    }
    fn q_wait(&self, _id: u64, _timeout_s: u64) -> DynFuture<QRes<tower_queue::WaitResp>> {
        unreachable_q()
    }
    fn q_renew(&self, _id: u64) -> DynFuture<QRes<tower_queue::Item>> {
        unreachable_q()
    }
    fn q_done(&self, _id: u64, _ok: bool, _error: Option<String>) -> DynFuture<QRes<tower_queue::Item>> {
        unreachable_q()
    }
    fn q_cancel(&self, _id: u64) -> DynFuture<QRes<tower_queue::Item>> {
        unreachable_q()
    }
    fn q_get(&self, _id: u64) -> DynFuture<QRes<tower_queue::Item>> {
        unreachable_q()
    }
    fn q_acquire(&self, _l: tower_queue::NewLease) -> DynFuture<QRes<tower_queue::Item>> {
        unreachable_q()
    }
    fn q_lease_renew(&self, _id: u64) -> DynFuture<QRes<tower_queue::Item>> {
        unreachable_q()
    }
    fn q_release(&self, _id: u64) -> DynFuture<QRes<tower_queue::Item>> {
        unreachable_q()
    }
}

/// Parse a /history body for one prompt id into [`HistoryOk`].
pub fn parse_history(body: &Value, prompt_id: &str) -> Option<HistoryOk> {
    let entry = body.get(prompt_id)?;
    let status = entry.get("status").cloned().unwrap_or(Value::Null);
    let success = status.get("status_str").and_then(Value::as_str) == Some("success");
    let mut errors = Vec::new();
    if let Some(msgs) = status.get("messages").and_then(Value::as_array) {
        for m in msgs {
            if let Some(obj) = m.get(1) {
                let msg = obj.get("exception_message").and_then(Value::as_str).unwrap_or("");
                let ty = obj.get("exception_type").and_then(Value::as_str).unwrap_or("");
                let t = format!("{msg} {ty} ").trim().to_string();
                if !t.is_empty() {
                    errors.push(t);
                }
            }
        }
    }
    let image = entry
        .get("outputs")
        .and_then(Value::as_object)
        .and_then(|outs| {
            outs.values().find_map(|o| {
                o.get("images")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first())
                    .map(|img| (img["filename"].as_str().unwrap_or("").to_string(), img["subfolder"].as_str().unwrap_or("").to_string(), img["type"].as_str().unwrap_or("output").to_string()))
            })
        });
    Some(HistoryOk { success, errors, image })
}

pub fn clip400(s: &str) -> String {
    s.chars().take(400).collect()
}

/// Shared client for the routes' best-effort probes (status, interrupt).
pub fn shared_client() -> &'static reqwest::Client {
    static C: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    C.get_or_init(|| reqwest::Client::builder().timeout(Duration::from_secs(60)).build().expect("reqwest client"))
}

/// GET /system_stats with a 2 s budget (used by the worker and by GET /status).
pub async fn comfy_stats(client: &reqwest::Client, env: LabEnv) -> Option<Value> {
    client.get(format!("{}/system_stats", comfy_base(env))).timeout(Duration::from_secs(2)).send().await.ok()?.json().await.ok()
}

/// The real engine: loopback HTTP + `systemctl --user` + /proc/meminfo (+ tower-queued in queue mode).
pub struct LiveEngine {
    http: reqwest::Client,
    queue: tower_queue::http_client::nonblocking::Client,
    env: LabEnv,
}

impl LiveEngine {
    pub fn new(env: LabEnv) -> Self {
        LiveEngine { http: shared_client().clone(), queue: tower_queue::http_client::nonblocking::Client::new(&queue_base()), env }
    }

    async fn systemctl(env: LabEnv, sub: &str) {
        let u = unit(env);
        match tokio::process::Command::new("systemctl").args(["--user", sub, &u]).output().await {
            Ok(o) if o.status.success() => {}
            Ok(o) => tracing::warn!("systemctl --user {sub} {u}: {}", String::from_utf8_lossy(&o.stderr).trim()),
            Err(e) => tracing::warn!("systemctl --user {sub} {u}: {e}"),
        }
    }
}

/// One queue call outside the client's method list (GET /jobs/{id}).
async fn q_raw<T: serde::de::DeserializeOwned>(base: &str, method: &str, path: &str) -> QRes<T> {
    use tower_queue::http_client::{ClientError, nonblocking::call};
    let (st, b) = call(method, &format!("{base}{path}"), None, Duration::from_secs(10)).await?;
    if !(200..300).contains(&st) {
        return Err(QErr::Refused(format!("HTTP {st}: {}", String::from_utf8_lossy(&b).chars().take(200).collect::<String>())));
    }
    serde_json::from_slice(&b).map_err(|e| ClientError::Protocol(e.to_string()).into())
}

// `LiveEngine` has no `Default`: it needs the app's env prefix (`LabEnv`), which only the instance
// knows — there is deliberately no app-neutral fallback (ADR 0026 §5).

impl Engine for LiveEngine {
    fn model_unload(&self) -> DynFuture<Unload> {
        let http = self.http.clone();
        let base = gate_base(self.env);
        Box::pin(async move {
            // wait=180: the gate waits for in-flight model calls before it unloads; the client waits longer.
            let url = format!("{base}/_gate/unload?wait=180");
            match http.post(&url).timeout(Duration::from_secs(200)).header("Content-Type", "application/json").json(&json!({})).send().await {
                Ok(r) => match r.status().as_u16() {
                    409 => Unload::Busy,
                    503 => Unload::Hung,
                    501 => {
                        tracing::warn!("lab worker: Gate kann das Chat-Modell nicht entladen (501 unload_unsupported) — fahre fort");
                        Unload::Go
                    }
                    _ => Unload::Go,
                },
                // gate down (connection refused) = nothing can hold the cards.
                Err(_) => Unload::Go,
            }
        })
    }

    fn mem_available_gb(&self) -> DynFuture<f64> {
        Box::pin(async {
            match tokio::fs::read_to_string("/proc/meminfo").await {
                Ok(s) => s
                    .lines()
                    .find(|l| l.starts_with("MemAvailable:"))
                    .and_then(|l| l.split_whitespace().nth(1))
                    .and_then(|k| k.parse::<f64>().ok())
                    .map(|kb| kb / 1_048_576.0)
                    .unwrap_or(0.0),
                Err(_) => 0.0,
            }
        })
    }

    fn unit_start(&self) -> DynFuture<()> {
        let env = self.env;
        Box::pin(async move { Self::systemctl(env, "start").await })
    }
    fn unit_stop(&self) -> DynFuture<()> {
        let env = self.env;
        Box::pin(async move { Self::systemctl(env, "stop").await })
    }
    fn unit_active(&self) -> DynFuture<bool> {
        let env = self.env;
        Box::pin(async move {
            tokio::process::Command::new("systemctl")
                .args(["--user", "is-active", "--quiet", &unit(env)])
                .output()
                .await
                .map(|o| o.status.success())
                .unwrap_or(false)
        })
    }
    fn comfy_up(&self) -> DynFuture<bool> {
        let http = self.http.clone();
        let env = self.env;
        Box::pin(async move { comfy_stats(&http, env).await.is_some() })
    }
    fn upload_image(&self, name: String, bytes: Vec<u8>) -> DynFuture<anyhow::Result<String>> {
        let http = self.http.clone();
        let base = comfy_base(self.env);
        Box::pin(async move {
            let part = reqwest::multipart::Part::bytes(bytes).file_name(name).mime_str("image/png")?;
            let form = reqwest::multipart::Form::new().part("image", part).text("overwrite", "true");
            let r = http.post(format!("{base}/upload/image")).timeout(Duration::from_secs(60)).multipart(form).send().await?;
            let status = r.status();
            let body: Value = r.json().await.map_err(|e| anyhow::anyhow!("upload/image ({status}): invalid json: {e}"))?;
            if !status.is_success() {
                anyhow::bail!("upload/image ({status}): {}", clip400(&body.to_string()));
            }
            let got = body["name"].as_str().ok_or_else(|| anyhow::anyhow!("upload/image: no name in {}", clip400(&body.to_string())))?;
            // current ComfyUI already folds the subfolder into `name`; prefix defensively anyway.
            let sub = body["subfolder"].as_str().unwrap_or("");
            let full = if !sub.is_empty() && !got.starts_with(&format!("{sub}/")) { format!("{sub}/{got}") } else { got.to_string() };
            Ok(full)
        })
    }
    fn queue_prompt(&self, graph: Value) -> DynFuture<anyhow::Result<String>> {
        let http = self.http.clone();
        let base = comfy_base(self.env);
        Box::pin(async move {
            let r = http.post(format!("{base}/prompt")).timeout(Duration::from_secs(30)).json(&json!({"prompt": graph, "client_id": "zwerk-lab"})).send().await?;
            let status = r.status();
            let body: Value = r.json().await.map_err(|e| anyhow::anyhow!("prompt ({status}): invalid json: {e}"))?;
            if !status.is_success() {
                // a bad graph answers 400 with a JSON error body: first 400 chars become the row error.
                anyhow::bail!("{}", clip400(&body.to_string()));
            }
            body["prompt_id"].as_str().map(str::to_string).ok_or_else(|| anyhow::anyhow!("prompt: no prompt_id in {}", clip400(&body.to_string())))
        })
    }
    fn history(&self, prompt_id: String) -> DynFuture<anyhow::Result<Option<HistoryOk>>> {
        let http = self.http.clone();
        let base = comfy_base(self.env);
        Box::pin(async move {
            let body: Value = http.get(format!("{base}/history/{prompt_id}")).timeout(Duration::from_secs(10)).send().await?.json().await?;
            Ok(parse_history(&body, &prompt_id))
        })
    }
    fn view(&self, filename: String, subfolder: String, kind: String) -> DynFuture<anyhow::Result<Vec<u8>>> {
        let http = self.http.clone();
        let base = comfy_base(self.env);
        Box::pin(async move {
            let r = http
                .get(format!("{base}/view"))
                .query(&[("filename", filename.as_str()), ("subfolder", subfolder.as_str()), ("type", kind.as_str())])
                .timeout(Duration::from_secs(30))
                .send()
                .await?;
            anyhow::ensure!(r.status().is_success(), "view: HTTP {}", r.status());
            Ok(r.bytes().await?.to_vec())
        })
    }
    fn interrupt(&self) -> DynFuture<()> {
        let http = self.http.clone();
        let base = comfy_base(self.env);
        Box::pin(async move {
            let _ = http.post(format!("{base}/interrupt")).timeout(Duration::from_secs(5)).json(&json!({})).send().await;
        })
    }
    fn sleep(&self, d: Duration) -> DynFuture<()> {
        Box::pin(async move { tokio::time::sleep(d).await })
    }

    fn model_loaded(&self) -> DynFuture<bool> {
        let http = self.http.clone();
        let base = gate_base(self.env);
        Box::pin(async move {
            let Ok(r) = http.get(format!("{base}/_gate/health")).timeout(Duration::from_secs(3)).send().await else { return false };
            r.json::<Value>().await.is_ok_and(|v| v["loaded"].as_bool() == Some(true))
        })
    }
    fn q_enqueue(&self, j: tower_queue::NewJob) -> DynFuture<QRes<tower_queue::Item>> {
        let q = self.queue.clone();
        Box::pin(async move { Ok(q.enqueue(&j).await?) })
    }
    fn q_wait(&self, id: u64, timeout_s: u64) -> DynFuture<QRes<tower_queue::WaitResp>> {
        let q = self.queue.clone();
        Box::pin(async move { Ok(q.wait(id, timeout_s).await?) })
    }
    fn q_renew(&self, id: u64) -> DynFuture<QRes<tower_queue::Item>> {
        let q = self.queue.clone();
        Box::pin(async move { Ok(q.renew(id).await?) })
    }
    fn q_done(&self, id: u64, ok: bool, error: Option<String>) -> DynFuture<QRes<tower_queue::Item>> {
        let q = self.queue.clone();
        Box::pin(async move { Ok(q.step_done(id, ok, error).await?) })
    }
    fn q_cancel(&self, id: u64) -> DynFuture<QRes<tower_queue::Item>> {
        let q = self.queue.clone();
        Box::pin(async move { Ok(q.cancel(id).await?) })
    }
    fn q_get(&self, id: u64) -> DynFuture<QRes<tower_queue::Item>> {
        let base = self.queue.base.clone();
        Box::pin(async move { q_raw(&base, "GET", &format!("/jobs/{id}")).await })
    }
    fn q_acquire(&self, l: tower_queue::NewLease) -> DynFuture<QRes<tower_queue::Item>> {
        let q = self.queue.clone();
        Box::pin(async move { Ok(q.acquire(&l).await?) })
    }
    fn q_lease_renew(&self, id: u64) -> DynFuture<QRes<tower_queue::Item>> {
        let q = self.queue.clone();
        Box::pin(async move { Ok(q.lease_renew(id).await?) })
    }
    fn q_release(&self, id: u64) -> DynFuture<QRes<tower_queue::Item>> {
        let q = self.queue.clone();
        Box::pin(async move { Ok(q.release(id).await?) })
    }
}

// ── the loop ───────────────────────────────────────────────────────────────────────────────────────

/// Spawn the worker — called once from `routes()`, only when the instance's `<PREFIX>_LAB=on`.
pub fn spawn(db: Arc<Db>, data: PathBuf, inst: &LabInstance) {
    let env = inst.env();
    tokio::spawn(async move {
        run_loop(db, data, Arc::new(LiveEngine::new(env)), Config::live(env)).await;
    });
}

pub async fn run_loop(db: Arc<Db>, data: PathBuf, engine: Arc<dyn Engine>, cfg: Config) {
    tracing::info!("lab worker an (Engine {} · Gate {})", comfy_base(cfg.env), gate_base(cfg.env));
    let _ = startup_reset(&db);
    let _ = crate::runs::heartbeat(&db);
    let mut backoff: HashMap<i64, Instant> = HashMap::new();
    let mut last_done = Instant::now();
    loop {
        engine.sleep(cfg.poll).await;
        let _ = crate::runs::heartbeat(&db);
        backoff.retain(|_, t| Instant::now() < *t);
        match pick_pending(&db, &backoff).unwrap_or(None) {
            Some(row) => {
                process(&db, &data, &engine, &cfg, row).await;
                last_done = Instant::now();
            }
            None => {
                // idle: after idle_stop minutes with nothing pending, give the GPU back for good.
                if engine.unit_active().await && last_done.elapsed() >= cfg.idle_stop {
                    engine.unit_stop().await;
                    tracing::info!("lab worker: Engine nach {} min Leerlauf gestoppt", cfg.idle_stop.as_secs() / 60);
                    last_done = Instant::now();
                }
            }
        }
    }
}

/// One full attempt for one row. Queue mode: admission via tower-queued first (the daemon's model
/// hook replaces the up-front unload), then the attempt, then step-done; daemon unreachable ⇒ today's path.
async fn process(db: &Arc<Db>, data: &Path, engine: &Arc<dyn Engine>, cfg: &Config, row: RunRow) {
    let id = row.run_id;
    // ADR 0026: a Process tool is a local CPU job (headless Blender). No GPU, no model hand-off, no
    // tower-queue admission, no ComfyUI unit — none of that applies; it runs synchronously here.
    if crate::tools::get(&row.tool).map(|t| t.backend) == Some(LabBackend::Process) {
        process_local(db, data, engine, cfg, row).await;
        return;
    }
    if cfg.queue {
        mark_running(db, engine.as_ref(), id, "wartet auf GPU-Freigabe").await;
        let warm = engine.unit_active().await;
        match admit(db, engine, cfg, id, warm).await {
            Admit::Granted(t) => {
                attempt(db, data, engine, cfg, row, true).await;
                report(db, engine, id, t).await;
                return;
            }
            Admit::Fallback(why) => {
                tracing::warn!("lab run {id}: ohne Warteschlange weiter ({why})");
                set_phase(db, engine.as_ref(), id, "warte auf Chat-Modell").await;
            }
            Admit::Cancelled => return,
            Admit::Hung => {
                fail(db, id, "Chat-Modell hängt (503)");
                return;
            }
            Admit::Failed(e) => {
                fail(db, id, &e);
                return;
            }
        }
    } else {
        mark_running(db, engine.as_ref(), id, "warte auf Chat-Modell").await;
    }
    attempt(db, data, engine, cfg, row, false).await;
}

/// Hard wall-clock limit for one local Process run (a Blender factorize of up to 8 directions).
const PROCESS_JOB_TIMEOUT: Duration = Duration::from_secs(900);

/// The absolute Blender binary for Process tools: the instance env (`TW_BLENDER` / `ZWERK_BLENDER`),
/// else the per-user install (`$HOME/.local/bin/blender` — a systemd user unit has no `~/.local/bin`
/// on PATH, so a bare `blender` would not resolve), else plain `blender`.
pub fn blender_bin(env: LabEnv) -> String {
    if let Some(b) = env.var("BLENDER") {
        if !b.trim().is_empty() {
            return b;
        }
    }
    match std::env::var_os("HOME") {
        Some(h) => format!("{}/.local/bin/blender", Path::new(&h).display()),
        None => "blender".to_string(),
    }
}

/// The Process path: a local CPU tool (headless Blender, `tools/factorize/rig.py`). It runs to
/// completion right here — no tower-queue, no model hand-off, no RAM guard, no ComfyUI unit — and
/// writes the run's files into `<data>/lab/runs/<id>/`. `output_path` becomes `preview.png`, so the
/// existing `/view/{id}` still serves a picture; the full file list lands in `outputs_json`.
async fn process_local(db: &Arc<Db>, data: &Path, engine: &Arc<dyn Engine>, cfg: &Config, row: RunRow) {
    let id = row.run_id;
    // Process tools are TriebWerk-only so far → their phases are English (ADR 0018); the Graph
    // phases above stay German for zwerk.
    mark_running(db, engine.as_ref(), id, "preparing model").await;

    let params: Value = serde_json::from_str(&row.params_json).unwrap_or(Value::Null);
    let run_dir = data.join("lab").join("runs").join(id.to_string());
    if let Err(e) = std::fs::create_dir_all(&run_dir) {
        fail(db, id, &format!("run folder: {e}"));
        return;
    }
    // stage the model blob under its stored name (`zwerk-<sha>.<ext>`) so Blender imports by suffix;
    // a hard link (same filesystem) instead of reading a 100+ MB model into memory, else a copy
    let model_path = match stage_source(db, data, &row.source_sha, &run_dir) {
        Ok(p) => p,
        Err(e) => {
            fail(db, id, &clip400(&format!("model: {e:#}")));
            return;
        }
    };
    if !is_model_ext(model_path.extension().and_then(|e| e.to_str()).unwrap_or("")) {
        fail(db, id, "the selected source is not a 3D model (.glb .gltf .obj .stl .fbx) — upload a model and start again");
        return;
    }

    let job = json!({
        "model": model_path.display().to_string(),
        "out": run_dir.display().to_string(),
        "directions": params["directions"].as_i64().unwrap_or(1),
        "seed": params["seed"].as_u64().unwrap_or(0),
        "target_px": params["target_px"].as_i64().unwrap_or(256),
        "post": params["post"].as_str().unwrap_or("off"),
        "sheet": true,
    });
    let job_path = run_dir.join("job.json");
    let rig_path = run_dir.join("rig.py");
    if let Err(e) = std::fs::write(&job_path, serde_json::to_vec_pretty(&job).unwrap_or_default()) {
        fail(db, id, &format!("job.json: {e}"));
        return;
    }
    // embed the rig so the run needs no path into the repo at all
    if let Err(e) = std::fs::write(&rig_path, include_str!("../tools/factorize/rig.py")) {
        fail(db, id, &format!("rig.py: {e}"));
        return;
    }

    let bin = blender_bin(cfg.env);
    tracing::info!("lab run {id}: factorize — Blender {bin}");
    set_phase(db, engine.as_ref(), id, "starting Blender").await;
    // every `LABPROGRESS …` line of the rig becomes the run's phase (the cockpit polls it every 2 s);
    // a run the user stopped (route marks it cancelled) kills Blender at the next stdout line
    let pdb = db.clone();
    let mut last_check = Instant::now();
    let on_line = move |progress: Option<&str>| -> bool {
        if let Some(p) = progress {
            if let Some(phase) = progress_phase(p) {
                let _ = pdb.write(|c| Ok(c.execute("UPDATE lab_runs SET phase = ? WHERE run_id = ? AND status = 'running'", rusqlite::params![phase, id])?));
            }
        }
        if last_check.elapsed() >= Duration::from_secs(1) {
            last_check = Instant::now();
            return run_status(&pdb, id).as_deref() == Some("running");
        }
        true
    };
    let (code, stdout, stderr) = match run_blender(&bin, &rig_path, &job_path, PROCESS_JOB_TIMEOUT, on_line).await {
        Ok(t) => t,
        Err(e) => {
            if run_status(db, id).as_deref() == Some("cancelled") {
                tracing::info!("lab run {id}: stopped by the user — Blender killed");
                return;
            }
            fail(db, id, &clip400(&format!("Blender: {e:#}")));
            return;
        }
    };
    let parsed = parse_rig_output(&stdout);
    if code != 0 || parsed.is_none() {
        fail(db, id, &clip400(&rig_failure(code, &stdout, &stderr)));
        return;
    }
    let outputs = parsed.unwrap();

    let preview = run_dir.join("preview.png");
    let path = preview.display().to_string();
    let outputs_json = serde_json::to_string(&json!({"frames": outputs["frames"], "sheet": outputs["sheet"]})).unwrap_or_default();
    match db.write(|c| {
        Ok(c.execute(
            "UPDATE lab_runs SET status = 'done', phase = 'done', error = NULL, output_path = ?, outputs_json = ?, finished_at = ? WHERE run_id = ? AND status = 'running'",
            rusqlite::params![path, outputs_json, now(), id],
        )?)
    }) {
        Ok(_) => tracing::info!("lab run {id}: done → {path}"),
        Err(e) => tracing::warn!("lab worker {id}: done: {e:#}"),
    }
}

/// The model formats the factorize rig imports (`tools/factorize/rig.py::import_model`).
pub const MODEL_EXTS: &[&str] = &["glb", "gltf", "obj", "stl", "fbx"];

pub fn is_model_ext(ext: &str) -> bool {
    MODEL_EXTS.contains(&ext.to_ascii_lowercase().as_str())
}

#[cfg(test)]
mod model_ext_tests {
    use super::*;

    /// A model uploaded before the fix sits in the store as `.bin` — the run still stages it as `.glb`.
    #[test]
    fn a_bin_stored_model_is_staged_under_its_model_extension() {
        let dir = std::env::temp_dir().join(format!("mod-lab-modelext-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("blob.bin");
        std::fs::write(&f, b"glTF\x02\x00\x00\x00rest").unwrap();
        assert_eq!(model_ext_of(Some("Meshy_texture.GLB"), &f).as_deref(), Some("glb"));
        assert_eq!(model_ext_of(Some("chair.obj"), &f).as_deref(), Some("obj"));
        assert_eq!(model_ext_of(None, &f).as_deref(), Some("glb"), "GLB magic without a name");
        std::fs::write(&f, b"\x89PNG....").unwrap();
        assert_eq!(model_ext_of(Some("photo.png"), &f), None, "an image stays not-a-model");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The model extension of a stored blob that the kernel recorded as `bin`: the original file name's
/// suffix when it is a model format, else `glb` when the file starts with the GLB magic `glTF`.
fn model_ext_of(orig_name: Option<&str>, path: &Path) -> Option<String> {
    if let Some(e) = orig_name.and_then(|n| n.rsplit_once('.')).map(|(_, e)| e.to_ascii_lowercase()) {
        if is_model_ext(&e) {
            return Some(e);
        }
    }
    use std::io::Read;
    let mut magic = [0u8; 4];
    std::fs::File::open(path).ok()?.read_exact(&mut magic).ok()?;
    (&magic == b"glTF").then(|| "glb".to_string())
}

/// Put the stored source file into the run folder as `zwerk-<sha>.<ext>`: hard link when the store and
/// the run folder share a filesystem (always, both live under `<data>`), else a copy.
fn stage_source(db: &Arc<Db>, data: &Path, sha: &str, run_dir: &Path) -> anyhow::Result<PathBuf> {
    let ext: String = db
        .read(|c| Ok(c.query_row("SELECT ext FROM files WHERE sha256 = ?", [sha], |r| r.get::<_, String>(0)).optional()?))?
        .ok_or_else(|| anyhow::anyhow!("no files row for sha {}", clip400(sha)))?;
    let src = Store::new(data).original_path(sha, &ext);
    // the kernel store sniffs only images/PDF, so a model uploaded through `Store::put` sits as `.bin`;
    // Blender imports by suffix → stage it under the model extension (file name, else GLB magic)
    let stage_ext = if is_model_ext(&ext) {
        ext.clone()
    } else {
        let orig: Option<String> = db
            .read(|c| Ok(c.query_row("SELECT orig_name FROM files WHERE sha256 = ?", [sha], |r| r.get::<_, Option<String>>(0)).optional()?.flatten()))?;
        model_ext_of(orig.as_deref(), &src).unwrap_or(ext.clone())
    };
    let dest = run_dir.join(format!("zwerk-{sha}.{stage_ext}"));
    if dest.exists() {
        return Ok(dest);
    }
    if std::fs::hard_link(&src, &dest).is_err() {
        std::fs::copy(&src, &dest).map_err(|e| anyhow::anyhow!("{}: {e}", src.display()))?;
    }
    Ok(dest)
}

/// One rig progress line (`LABPROGRESS import` · `render 3 8` · `sheet`) → the phase the cockpit shows.
fn progress_phase(p: &str) -> Option<String> {
    let w: Vec<&str> = p.split_whitespace().collect();
    match w.as_slice() {
        ["import"] => Some("importing model".into()),
        ["fit"] => Some("framing model".into()),
        ["render", i, n] => Some(format!("rendering view {i}/{n}")),
        ["sheet"] => Some("building sprite sheet".into()),
        _ => None,
    }
}

/// The human-readable reason a rig run failed: the rig's own `{"ok":false,"error":…}` line when it
/// wrote one, else the last lines of stderr (Blender's traceback ends with the actual exception).
fn rig_failure(code: i32, stdout: &str, stderr: &str) -> String {
    let own = stdout.lines().rev().find_map(|l| {
        let v: Value = serde_json::from_str(l.trim()).ok()?;
        (v["ok"].as_bool() == Some(false)).then(|| v["error"].as_str().unwrap_or("").to_string())
    });
    if let Some(msg) = own.filter(|m| !m.trim().is_empty()) {
        return format!("Blender: {}", msg.trim());
    }
    let tail: Vec<&str> = stderr.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let tail = tail[tail.len().saturating_sub(3)..].join(" · ");
    if tail.is_empty() { format!("Blender exited with code {code} and no message") } else { format!("Blender (exit {code}): {tail}") }
}

/// Spawn `<blender> --background --factory-startup --python <rig> -- --job <job>`, stream its stdout
/// line by line (`on_line(Some(progress))` for a `LABPROGRESS …` line, `on_line(None)` otherwise; it
/// answers false to stop the run), collect stderr, and kill Blender after `timeout` or on a stop
/// (dropping the future drops the child; `kill_on_drop` then stops Blender).
async fn run_blender(
    bin: &str,
    rig: &Path,
    job: &Path,
    timeout: Duration,
    mut on_line: impl FnMut(Option<&str>) -> bool + Send,
) -> anyhow::Result<(i32, String, String)> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
    let mut cmd = tokio::process::Command::new(bin);
    cmd.arg("--background")
        .arg("--factory-startup")
        .arg("--python")
        .arg(rig)
        .arg("--")
        .arg("--job")
        .arg(job)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|e| anyhow::anyhow!("could not start {bin}: {e}"))?;
    let stdout = child.stdout.take().ok_or_else(|| anyhow::anyhow!("no stdout pipe"))?;
    let mut stderr = child.stderr.take().ok_or_else(|| anyhow::anyhow!("no stderr pipe"))?;
    let err_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        let _ = stderr.read_to_end(&mut buf).await;
        String::from_utf8_lossy(&buf).into_owned()
    });
    let work = async move {
        let mut lines = BufReader::new(stdout).lines();
        let mut out = String::new();
        while let Some(line) = lines.next_line().await? {
            if !on_line(line.strip_prefix("LABPROGRESS ").map(str::trim)) {
                return Err(anyhow::anyhow!("stopped"));
            }
            out.push_str(&line);
            out.push('\n');
        }
        let status = child.wait().await?;
        anyhow::Ok((status.code().unwrap_or(-1), out))
    };
    let (code, out) = match tokio::time::timeout(timeout, work).await {
        Ok(r) => r?,
        Err(_) => return Err(anyhow::anyhow!("timed out after {} s", timeout.as_secs())),
    };
    Ok((code, out, err_task.await.unwrap_or_default()))
}

/// The rig's contract: its last stdout line is `{"ok":true,"frames":[…],"sheet":…}`. Search backwards
/// past Blender's own chatter for that line; anything else (or `ok:false`) is a failure.
fn parse_rig_output(stdout: &str) -> Option<Value> {
    stdout.lines().rev().find_map(|l| {
        let t = l.trim();
        if t.is_empty() {
            return None;
        }
        let v: Value = serde_json::from_str(t).ok()?;
        (v["ok"].as_bool() == Some(true)).then_some(v)
    })
}

/// unload (skipped when the queue granted) → RAM guard → engine up → upload → prompt → settle.
async fn attempt(db: &Arc<Db>, data: &Path, engine: &Arc<dyn Engine>, cfg: &Config, row: RunRow, granted: bool) {
    let id = row.run_id;
    if !granted {
        match engine.model_unload().await {
            Unload::Busy => {
                set_phase(db, engine.as_ref(), id, "Chat-Modell antwortet noch").await;
                if let Err(e) = db.write(|c| Ok(c.execute("UPDATE lab_runs SET status = 'pending', started_at = NULL WHERE run_id = ?", [id])?)) {
                    tracing::warn!("lab worker {id}: busy: {e:#}");
                }
                // heartbeat through the wait so MCP never sees a stale worker; the run_loop's in-memory
                // backoff map keeps this row from being re-picked before the back-off elapsed.
                beat(db, engine, cfg.retry_backoff).await;
                return;
            }
            Unload::Hung => {
                fail(db, id, "Chat-Modell hängt (503)");
                return;
            }
            Unload::Go => {}
        }
    }

    // RAM guard: the local model reloads within ~10 s of an unload (another service calls it
    // constantly), so a reload that raced ahead of us shows here as a shrunken MemAvailable.
    // Queue mode: the grant already proved MemAvailable ≥ the claim; this only catches a model
    // reload in the window between grant and engine start (the model does not queue before step 8).
    // A running unit already holds the Klein set (~31 GB RSS): MemAvailable then can never reach the
    // threshold, and the job needs no new RAM — the guard only protects an engine START.
    let mut ram_ok = engine.unit_active().await;
    for try_no in 0..if ram_ok { 0 } else { cfg.max_ram_retries.max(1) } {
        if engine.mem_available_gb().await >= cfg.min_ram_gb {
            ram_ok = true;
            break;
        }
        if try_no + 1 < cfg.max_ram_retries.max(1) {
            tracing::info!("lab run {id}: RAM-Guard greift — Chat-Modell wird erneut entladen");
            engine.model_unload().await;
        }
    }
    if !ram_ok {
        fail(db, id, "zu wenig RAM frei");
        return;
    }

    if !engine.unit_active().await {
        set_phase(db, engine.as_ref(), id, "starte Engine").await;
        engine.unit_start().await;
    }
    if !wait_comfy_up(db, engine, cfg).await {
        requeue(db, id, row.attempts, "Engine wurde beendet");
        return;
    }

    let params: Value = serde_json::from_str(&row.params_json).unwrap_or(Value::Null);
    // Nachbessern: the source is a finished run's output (the base), not the stored original
    let base_out: Option<PathBuf> = params["from_run"].as_i64().map(|rid| {
        crate::runs::get_run(db, rid)
            .ok()
            .and_then(|r| r["output_path"].as_str().map(PathBuf::from))
            .unwrap_or_else(|| crate::runs::output_path(data, rid))
    });
    let grid = |k: &str| -> Option<crate::graph::Box4> {
        params[k].as_array().and_then(|a| {
            let v: Vec<u16> = a.iter().filter_map(|n| n.as_u64().map(|n| n.min(1000) as u16)).collect();
            (v.len() == 4).then(|| [v[0], v[1], v[2], v[3]])
        })
    };
    let crop = grid("crop");
    let src = match (&base_out, crop) {
        // Nachbessern with a box: only the crop around it goes to Klein (flattened on white)
        (Some(p), Some(c)) => crate::runs::fix_input(p, &c).map(|b| (format!("zwerk-run-{id}-crop.png"), b)),
        (Some(p), None) => std::fs::read(p).map(|b| (format!("zwerk-run-{id}-base.png"), b)).map_err(|e| anyhow::anyhow!("{}: {e}", p.display())),
        (None, _) => read_source(db, data, &row.source_sha),
    };
    let (comfy_name, bytes) = match src {
        Ok(v) => v,
        Err(e) => {
            fail(db, id, &format!("Quellbild fehlt: {e:#}"));
            return;
        }
    };
    let comfy_img = match engine.upload_image(comfy_name, bytes).await {
        Ok(n) => n,
        Err(e) => {
            // an upload that cannot even connect means the unit vanished between the check and now.
            requeue(db, id, row.attempts, &format!("Engine wurde beendet ({})", clip400(&format!("{e:#}"))));
            return;
        }
    };

    let prompt = params["prompt"].as_str().unwrap_or("").to_string();
    let steps = params["steps"].as_u64().unwrap_or(crate::graph::DEFAULT_STEPS as u64) as u32;
    let seed = params["seed"].as_u64().unwrap_or(0);
    let hex = params["hex"].as_str().filter(|s| !s.is_empty()).map(str::to_string);
    let bbox = grid("bbox");
    // the recolor node clips to the box on the picture Klein got: the crop when Nachbessern
    let graph_box = match (bbox, crop) {
        (Some(b), Some(c)) => Some(crate::runs::box_in(&b, &c)),
        _ => bbox,
    };
    let graph = build_graph(&Job { tool: &row.tool, prompt: &prompt, steps, seed, upload_name: &comfy_img, hex: hex.as_deref(), bbox: graph_box.as_ref() });
    let prompt_id = match engine.queue_prompt(graph).await {
        Ok(p) => p,
        Err(e) => {
            // bad graph / bad body: ComfyUI's own answer, clipped to 400 chars, is the row error.
            fail(db, id, &clip400(&format!("{e:#}")));
            return;
        }
    };
    if let Err(e) = db.write(|c| Ok(c.execute("UPDATE lab_runs SET comfy_prompt_id = ? WHERE run_id = ?", rusqlite::params![prompt_id, id])?)) {
        tracing::warn!("lab worker {id}: comfy_prompt_id: {e:#}");
    }
    // with a box, everything outside it is taken back from the base run (bit-exact)
    let paste = match (base_out, bbox) {
        (Some(p), Some(b)) => Some((p, b, crop)),
        _ => None,
    };
    settle_job(db, data, engine, cfg, id, row.attempts, &prompt_id, paste).await;
}

/// Sleep `wait` in ≤250 ms chunks, heartbeating between them.
async fn beat(db: &Db, engine: &Arc<dyn Engine>, wait: Duration) {
    let chunks = (wait.as_millis().max(1) / 250 + 1) as u32;
    for _ in 0..chunks {
        engine.sleep(wait / chunks).await;
        let _ = crate::runs::heartbeat(db);
    }
}

async fn wait_comfy_up(db: &Db, engine: &Arc<dyn Engine>, cfg: &Config) -> bool {
    let started = Instant::now();
    loop {
        if engine.comfy_up().await {
            return true;
        }
        let _ = crate::runs::heartbeat(db);
        if started.elapsed() >= cfg.unit_wait {
            return false;
        }
        engine.sleep(cfg.history_poll).await;
    }
}

/// POST /prompt happened: watch /history every second, fetch /view the instant the status appears
/// (the unit may die ~6 s later when the local model reloads), persist the bytes verbatim, settle the row.
#[allow(clippy::too_many_arguments)]
async fn settle_job(
    db: &Arc<Db>,
    data: &Path,
    engine: &Arc<dyn Engine>,
    cfg: &Config,
    id: i64,
    attempts: i64,
    prompt_id: &str,
    paste: Option<(PathBuf, crate::graph::Box4, Option<crate::graph::Box4>)>,
) {
    set_phase(db, engine.as_ref(), id, "lade Modell").await;
    let started = Instant::now();
    loop {
        engine.sleep(cfg.history_poll).await;
        let _ = crate::runs::heartbeat(db);
        // cancel wins over everything: the route already marked the row 'cancelled' and interrupted.
        if run_status(db, id).as_deref() != Some("running") {
            tracing::info!("lab run {id}: nicht mehr running (abgebrochen) — Worker lässt los");
            return;
        }
        if started.elapsed() >= cfg.job_timeout {
            engine.interrupt().await;
            fail(db, id, "Zeitüberschreitung");
            return;
        }
        let h = match engine.history(prompt_id.to_string()).await {
            Ok(h) => h,
            Err(e) => {
                // transport error: most likely the unit vanished under us (the gate's before_load hook stops it).
                if engine.unit_active().await {
                    tracing::warn!("lab run {id}: history-Fehler bei aktiver Engine ({e:#}) — schaue weiter");
                    continue;
                }
                requeue(db, id, attempts, "Engine wurde beendet");
                return;
            }
        };
        let Some(h) = h else {
            if run_phase(db, id).as_deref() != Some("rechnet") {
                set_phase(db, engine.as_ref(), id, "rechnet").await;
            }
            continue;
        };
        if !h.success {
            let text = if h.errors.is_empty() { "Fehler (Details in ComfyUI)".to_string() } else { h.errors.join("; ") };
            let oom = text.to_lowercase().contains("out of memory") || text.contains("OutOfMemory");
            if oom {
                requeue(db, id, attempts, &clip400(&text));
            } else {
                fail(db, id, &clip400(&text));
            }
            return;
        }
        let Some((filename, subfolder, kind)) = h.image else {
            fail(db, id, "kein Ausgabebild in ComfyUI-History");
            return;
        };
        // status was success → fetch the picture IMMEDIATELY, the unit may not live much longer.
        let bytes = match engine.view(filename, subfolder, kind).await {
            Ok(b) => b,
            Err(e) => {
                requeue(db, id, attempts, &format!("Engine wurde beendet ({})", clip400(&format!("{e:#}"))));
                return;
            }
        };
        let bytes = match &paste {
            Some((base, b, c)) => match crate::runs::paste_back(base, &bytes, b, c.as_ref()) {
                Ok(v) => v,
                Err(e) => {
                    fail(db, id, &clip400(&format!("Nachbessern: {e:#}")));
                    return;
                }
            },
            None => bytes,
        };
        let out = crate::runs::output_path(data, id);
        if let Err(e) = std::fs::create_dir_all(out.parent().unwrap()) {
            fail(db, id, &format!("output: {e}"));
            return;
        }
        if let Err(e) = std::fs::write(&out, &bytes) {
            fail(db, id, &format!("output: {e}"));
            return;
        }
        let path = out.display().to_string();
        // the row is still 'running' here (checked every second) — the WHERE keeps a cancelled row
        // from being resurrected by a job that finished during the cancel.
        match db.write(|c| {
            Ok(c.execute(
                "UPDATE lab_runs SET status = 'done', phase = 'fertig', error = NULL, output_path = ?, finished_at = ? WHERE run_id = ? AND status = 'running'",
                rusqlite::params![path, now(), id],
            )?)
        }) {
            Ok(_) => tracing::info!("lab run {id}: fertig → {path}"),
            Err(e) => tracing::warn!("lab worker {id}: done: {e:#}"),
        }
        return;
    }
}

/// Read the source picture from the file store → (unique LoadImage name for ComfyUI, bytes).
fn read_source(db: &Arc<Db>, data: &Path, sha: &str) -> anyhow::Result<(String, Vec<u8>)> {
    let data = data.to_path_buf();
    let sha = sha.to_string();
    let ext: String = db
        .read(|c| Ok(c.query_row("SELECT ext FROM files WHERE sha256 = ?", [&sha], |r| r.get::<_, String>(0)).optional()?))?
        .ok_or_else(|| anyhow::anyhow!("files-Zeile für sha {} fehlt", clip400(&sha)))?;
    let path = Store::new(&data).original_path(&sha, &ext);
    let bytes = std::fs::read(&path).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    Ok((format!("zwerk-{sha}.{ext}"), bytes))
}

// ── tests: the state machine against a FakeEngine over a temp DB ───────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// A fake with switchable outcomes. `tool` steers /history; queues pop per call.
    struct Fake {
        unload: Mutex<VecDeque<Unload>>,
        mem: Mutex<VecDeque<f64>>,
        active: AtomicBool,
        stopped: AtomicBool,
        unload_calls: AtomicUsize,
        history_mode: HistoryMode,
        polls: AtomicUsize,
        sleep_ms: AtomicUsize,
        /// Some = an in-process queue daemon (the real pure scheduler) answers the q_* calls.
        queue: Mutex<Option<tower_queue::sched::Sched>>,
        model: AtomicBool,
        hooks_fired: AtomicUsize,
        renews: AtomicUsize,
    }

    /// The contract with the rig: every `LABPROGRESS …` line `tools/factorize/rig.py::progress` prints
    /// must land on a phase here — a rig line that falls through the match would leave the cockpit
    /// showing the previous phase for the rest of the run.
    #[test]
    fn rig_progress_lines_become_phases() {
        assert_eq!(progress_phase("import").as_deref(), Some("importing model"));
        assert_eq!(progress_phase("fit").as_deref(), Some("framing model"));
        assert_eq!(progress_phase("render 3 8").as_deref(), Some("rendering view 3/8"));
        assert_eq!(progress_phase("sheet").as_deref(), Some("building sprite sheet"));
        assert_eq!(progress_phase("unknown stage"), None, "a rig line we do not know leaves the phase as it is");
    }

    fn ms() -> u64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64
    }

    fn test_sched() -> tower_queue::sched::Sched {
        use tower_queue::sched::{DevKind, Device, Resources, Timing};
        let dev = |n: &str, kind, total| Device { name: n.into(), kind, label: None, total, margin: 0 };
        tower_queue::sched::Sched::new(Resources {
            devices: vec![dev("gpu0", DevKind::Gpu { index: 0 }, 16303), dev("ram", DevKind::Ram, 63632)],
            lanes: vec!["llm".into(), "gpu".into(), "net".into()],
            timing: Timing::default(),
        })
    }

    impl Fake {
        fn with_queue(self: &Arc<Self>) -> Arc<Self> {
            *self.queue.lock().unwrap() = Some(test_sched());
            self.clone()
        }
        /// One daemon round: tick, fire hooks (the gate answers 200 → unloads), persist nothing.
        fn q<T>(&self, f: impl FnOnce(&mut tower_queue::sched::Sched, u64) -> Result<T, tower_queue::sched::SchedErr>) -> DynFuture<QRes<T>>
        where
            T: Send + 'static,
        {
            let mut g = self.queue.lock().unwrap();
            let Some(s) = g.as_mut() else { return unreachable_q() };
            let now = ms();
            let out = f(s, now).map_err(|e| QErr::Refused(e.message));
            let mut hooks = s.tick(now);
            while !hooks.is_empty() {
                for h in hooks {
                    self.hooks_fired.fetch_add(1, Ordering::SeqCst);
                    self.model.store(false, Ordering::SeqCst);
                    s.hook_result(h.lease, Ok(()), now);
                }
                hooks = s.tick(now);
            }
            Box::pin(async move { out })
        }
        fn q_item(&self, id: u64) -> tower_queue::Item {
            self.queue.lock().unwrap().as_ref().unwrap().get(id).cloned().unwrap()
        }
        fn q_items(&self) -> Vec<tower_queue::Item> {
            let g = self.queue.lock().unwrap();
            let s = g.as_ref().unwrap();
            (1..50).filter_map(|i| s.get(i).cloned()).collect()
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum HistoryMode {
        /// /history answers Ok forever empty (until the job timeout — not used by these tests).
        #[allow(dead_code)]
        Empty,
        /// transport error (connection refused) — and the unit "dies" with it.
        Vanish,
        /// history says: CUDA out of memory.
        Oom,
        /// first call empty ("rechnet"), second: success with one image.
        OkAfter,
    }

    impl Fake {
        fn new(mode: HistoryMode) -> Arc<Fake> {
            Arc::new(Fake {
                unload: Mutex::new(VecDeque::from([Unload::Go])),
                mem: Mutex::new(VecDeque::from([30.0])),
                active: AtomicBool::new(false),
                stopped: AtomicBool::new(false),
                unload_calls: AtomicUsize::new(0),
                history_mode: mode,
                polls: AtomicUsize::new(0),
                sleep_ms: AtomicUsize::new(1),
                queue: Mutex::new(None),
                model: AtomicBool::new(false),
                hooks_fired: AtomicUsize::new(0),
                renews: AtomicUsize::new(0),
            })
        }
    }

    const VIEW_BYTES: &[u8] = b"\x89PNG\r\n\x1a\nFAKE-LAB-OUTPUT";

    impl Engine for Fake {
        fn model_unload(&self) -> DynFuture<Unload> {
            self.unload_calls.fetch_add(1, Ordering::SeqCst);
            let u = self.unload.lock().unwrap().pop_front().unwrap_or(Unload::Go);
            Box::pin(async move { u })
        }
        fn mem_available_gb(&self) -> DynFuture<f64> {
            let v = self.mem.lock().unwrap().pop_front().unwrap_or(30.0);
            Box::pin(async move { v })
        }
        fn unit_start(&self) -> DynFuture<()> {
            self.active.store(true, Ordering::SeqCst);
            Box::pin(async {})
        }
        fn unit_active(&self) -> DynFuture<bool> {
            let v = self.active.load(Ordering::SeqCst);
            Box::pin(async move { v })
        }
        fn unit_stop(&self) -> DynFuture<()> {
            self.active.store(false, Ordering::SeqCst);
            self.stopped.store(true, Ordering::SeqCst);
            Box::pin(async {})
        }
        fn comfy_up(&self) -> DynFuture<bool> {
            let v = self.active.load(Ordering::SeqCst);
            Box::pin(async move { v })
        }
        fn upload_image(&self, name: String, _bytes: Vec<u8>) -> DynFuture<anyhow::Result<String>> {
            Box::pin(async move { Ok(name) })
        }
        fn queue_prompt(&self, _graph: Value) -> DynFuture<anyhow::Result<String>> {
            Box::pin(async { Ok("prompt-1".to_string()) })
        }
        fn history(&self, _id: String) -> DynFuture<anyhow::Result<Option<HistoryOk>>> {
            let n = self.polls.fetch_add(1, Ordering::SeqCst);
            match self.history_mode {
                HistoryMode::Empty => Box::pin(async { Ok(None) }),
                HistoryMode::Vanish => {
                    self.active.store(false, Ordering::SeqCst); // the unit died under us
                    Box::pin(async { Err(anyhow::anyhow!("connection refused")) })
                }
                HistoryMode::Oom => Box::pin(async {
                    Ok(Some(HistoryOk {
                        success: false,
                        errors: vec!["CUDA out of memory. Tried to allocate 2.00 GiB torch.OutOfMemoryError".into()],
                        image: None,
                    }))
                }),
                HistoryMode::OkAfter => {
                    if n == 0 {
                        return Box::pin(async { Ok(None) });
                    }
                    Box::pin(async {
                        Ok(Some(HistoryOk { success: true, errors: vec![], image: Some(("zwerk_lab_00001.png".into(), "".into(), "output".into())) }))
                    })
                }
            }
        }
        fn view(&self, _f: String, _s: String, _k: String) -> DynFuture<anyhow::Result<Vec<u8>>> {
            Box::pin(async { Ok(VIEW_BYTES.to_vec()) })
        }
        fn interrupt(&self) -> DynFuture<()> {
            Box::pin(async {})
        }
        fn sleep(&self, _d: Duration) -> DynFuture<()> {
            // fixed real tick (ignores d): yields long enough that observer tasks see every
            // phase written between awaits (tests widen sleep_ms where a collector watches).
            let d = Duration::from_millis(self.sleep_ms.load(Ordering::SeqCst) as u64);
            Box::pin(async move { tokio::time::sleep(d).await })
        }
        fn model_loaded(&self) -> DynFuture<bool> {
            let v = self.model.load(Ordering::SeqCst);
            Box::pin(async move { v })
        }
        fn q_enqueue(&self, j: tower_queue::NewJob) -> DynFuture<QRes<tower_queue::Item>> {
            self.q(|s, now| s.enqueue(j, now))
        }
        fn q_wait(&self, id: u64, _t: u64) -> DynFuture<QRes<tower_queue::WaitResp>> {
            // tick first (admission happens in the daemon's round), then take
            let _ = self.q(|_, _| Ok(()));
            self.q(|s, now| s.take(id, now).map(|(item, grant)| tower_queue::WaitResp { item, grant }))
        }
        fn q_renew(&self, id: u64) -> DynFuture<QRes<tower_queue::Item>> {
            self.renews.fetch_add(1, Ordering::SeqCst);
            self.q(|s, now| s.renew(id, now))
        }
        fn q_done(&self, id: u64, ok: bool, error: Option<String>) -> DynFuture<QRes<tower_queue::Item>> {
            self.q(|s, now| s.step_done(id, ok, error, now))
        }
        fn q_cancel(&self, id: u64) -> DynFuture<QRes<tower_queue::Item>> {
            self.q(|s, now| s.cancel(id, now))
        }
        fn q_get(&self, id: u64) -> DynFuture<QRes<tower_queue::Item>> {
            self.q(|s, _| s.get(id).cloned().ok_or(tower_queue::sched::SchedErr { status: 404, code: "not_found", message: "no".into() }))
        }
        fn q_acquire(&self, l: tower_queue::NewLease) -> DynFuture<QRes<tower_queue::Item>> {
            self.q(|s, now| s.acquire(l, now))
        }
        fn q_lease_renew(&self, id: u64) -> DynFuture<QRes<tower_queue::Item>> {
            self.q(|s, now| s.renew(id, now))
        }
        fn q_release(&self, id: u64) -> DynFuture<QRes<tower_queue::Item>> {
            self.q(|s, now| s.release(id, now))
        }
    }

    fn cfg() -> Config {
        Config {
            poll: Duration::from_millis(2),
            history_poll: Duration::from_millis(1),
            job_timeout: Duration::from_secs(10),
            unit_wait: Duration::from_millis(200),
            idle_stop: Duration::from_millis(30),
            retry_backoff: Duration::from_millis(10),
            max_ram_retries: 3,
            min_ram_gb: 24.0,
            queue: false,
            queue_wait: Duration::from_millis(1),
            queue_max_wait: Duration::from_secs(5),
            queue_renew: Duration::from_millis(5),
            queue_ttl_s: 120,
            env: crate::LabEnv::new("ZWERK"),
        }
    }

    /// Temp DB with core + lab schema (this module registered → its migrations run in `Db::open`), and
    /// one fake source picture in the file store. App-neutral: no app crate, no domain tables.
    fn setup(tag: &str) -> (Arc<Db>, PathBuf, String) {
        crate::test_init();
        let dir = std::env::temp_dir().join(format!("zwerk-lab-worker-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Db::open(&dir.join("zwerk.db")).unwrap());
        let sha = format!("{tag}{}", "a".repeat(56 - tag.len()));
        let store = Store::new(&dir);
        let path = store.original_path(&sha, "png");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"source-png-bytes").unwrap();
        db.write(|c| {
            Ok(c.execute("INSERT INTO files (sha256, ext, mime, bytes, created_at) VALUES (?, 'png', 'image/png', 16, ?)", rusqlite::params![sha, now()])?)
        })
        .unwrap();
        (db, dir, sha)
    }

    fn seed(db: &Db, sha: &str, status: &str, attempts: i64) -> i64 {
        db.write(|c| {
            c.execute(
                "INSERT INTO lab_runs (artikel_no, product_id, tool, params_json, source_sha, status, phase, actor, attempts, created_at) \
                 VALUES (511, 1, 'freisteller', '{\"prompt\":\"p\",\"steps\":2,\"seed\":3,\"hex\":null}', ?, ?, 'wartet', 't', ?, ?)",
                rusqlite::params![sha, status, attempts, now()],
            )?;
            Ok(c.last_insert_rowid())
        })
        .unwrap()
    }

    fn row(db: &Db, id: i64) -> Value {
        crate::runs::get_run(db, id).unwrap()
    }

    fn reload_row(db: &Arc<Db>, id: i64) -> RunRow {
        db.read(|c| {
            Ok(c.query_row(
                "SELECT run_id, tool, params_json, source_sha, attempts FROM lab_runs WHERE run_id = ?",
                [id],
                |r| Ok(RunRow { run_id: r.get(0)?, tool: r.get(1)?, params_json: r.get(2)?, source_sha: r.get(3)?, attempts: r.get(4)? }),
            )?)
        })
        .unwrap()
    }

    async fn run_one(db: &Arc<Db>, data: &Path, fake: &Arc<Fake>, id: i64) {
        let engine: Arc<dyn Engine> = fake.clone();
        process(db, data, &engine, &cfg(), reload_row(db, id)).await;
    }

    #[tokio::test]
    async fn happy_path_pending_to_done() {
        let (db, dir, sha) = setup("happy");
        let fake = Fake::new(HistoryMode::OkAfter);
        fake.sleep_ms.store(6, Ordering::SeqCst); // each await window wide enough for the 1 ms collector
        let id = seed(&db, &sha, "pending", 0);

        // collect every phase the row passes through while the job runs
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let (poll_db, poll_id, seen2) = (db.clone(), id, seen.clone());
        let collector = tokio::spawn(async move {
            loop {
                if let Some(p) = run_phase(&poll_db, poll_id) {
                    let mut s = seen2.lock().unwrap();
                    if s.last().map(String::as_str) != Some(p.as_str()) {
                        s.push(p);
                    }
                }
                let done = run_status(&poll_db, poll_id).is_some_and(|s| s != "pending" && s != "running");
                if done {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        });

        run_one(&db, &dir, &fake, id).await;
        collector.await.unwrap();

        let r = row(&db, id);
        assert_eq!(r["status"], "done");
        assert_eq!(r["phase"], "fertig");
        assert_eq!(r["comfy_prompt_id"], "prompt-1");
        let out = r["output_path"].as_str().unwrap();
        assert_eq!(std::fs::read(out).unwrap(), VIEW_BYTES, "out.png holds the /view bytes verbatim");
        assert!(std::path::Path::new(out).ends_with("lab/runs/{id}/out.png".replace("{id}", &id.to_string()).as_str()));
        let seen = seen.lock().unwrap();
        for want in ["warte auf Chat-Modell", "starte Engine", "rechnet", "fertig"] {
            assert!(seen.iter().any(|p| p == want), "phase '{want}' never seen; saw {seen:?}");
        }
        assert!(fake.stopped.load(Ordering::SeqCst) == false);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn unload_409_keeps_row_pending_with_phase() {
        let (db, dir, sha) = setup("busy");
        let fake = Fake::new(HistoryMode::OkAfter);
        *fake.unload.lock().unwrap() = VecDeque::from([Unload::Busy]);
        let id = seed(&db, &sha, "pending", 0);
        run_one(&db, &dir, &fake, id).await;
        let r = row(&db, id);
        assert_eq!(r["status"], "pending", "409 must not consume the run");
        assert_eq!(r["phase"], "Chat-Modell antwortet noch");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn engine_vanish_mid_job_requeues_once_then_errors() {
        let (db, dir, sha) = setup("vanish");
        let fake = Fake::new(HistoryMode::Vanish);
        let id = seed(&db, &sha, "pending", 0);

        run_one(&db, &dir, &fake, id).await;
        let r = row(&db, id);
        assert_eq!((r["status"].as_str(), r["attempts"].as_i64()), (Some("pending"), Some(1)), "first vanish re-queues");
        assert_eq!(r["phase"], "Engine wurde beendet – neuer Versuch");

        run_one(&db, &dir, &fake, id).await;
        let r = row(&db, id);
        assert_eq!(r["status"], "error", "second failure errors the row");
        assert!(r["error"].as_str().unwrap().contains("Engine wurde beendet"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cuda_oom_retries_once_then_errors() {
        let (db, dir, sha) = setup("oom");
        let fake = Fake::new(HistoryMode::Oom);
        let id = seed(&db, &sha, "pending", 0);

        run_one(&db, &dir, &fake, id).await;
        let r = row(&db, id);
        assert_eq!((r["status"].as_str(), r["attempts"].as_i64()), (Some("pending"), Some(1)));

        run_one(&db, &dir, &fake, id).await;
        let r = row(&db, id);
        assert_eq!(r["status"], "error");
        let err = r["error"].as_str().unwrap().to_lowercase();
        assert!(err.contains("out of memory"), "error keeps the OOM text: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn startup_reset_errors_running_rows() {
        let (db, dir, sha) = setup("reset");
        let id = seed(&db, &sha, "running", 0);
        startup_reset(&db).unwrap();
        let r = row(&db, id);
        assert_eq!((r["status"].as_str(), r["error"].as_str()), (Some("error"), Some("zwerk neu gestartet")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn ram_guard_trips_after_three_low_reads() {
        let (db, dir, sha) = setup("ram");
        let fake = Fake::new(HistoryMode::OkAfter);
        *fake.mem.lock().unwrap() = VecDeque::from([10.0, 10.0, 10.0]);
        let id = seed(&db, &sha, "pending", 0);
        run_one(&db, &dir, &fake, id).await;
        let r = row(&db, id);
        assert_eq!(r["status"], "error");
        assert_eq!(r["error"], "zu wenig RAM frei");
        assert_eq!(fake.unload_calls.load(Ordering::SeqCst), 3, "unload + zwei re-entladungen vor dem dritten check");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn ram_guard_skipped_while_engine_runs() {
        let (db, dir, sha) = setup("ramwarm");
        let fake = Fake::new(HistoryMode::OkAfter);
        fake.active.store(true, Ordering::SeqCst);
        *fake.mem.lock().unwrap() = VecDeque::from([10.0, 10.0, 10.0]);
        let id = seed(&db, &sha, "pending", 0);
        run_one(&db, &dir, &fake, id).await;
        assert_eq!(row(&db, id)["status"], "done", "a warm engine needs no free RAM");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cancelled_row_is_left_alone_by_the_worker() {
        let (db, dir, sha) = setup("cancel");
        let fake = Fake::new(HistoryMode::Empty); // history stays empty forever
        let id = seed(&db, &sha, "pending", 0);
        let cancel_db = db.clone();
        let cancel = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(15)).await; // mid settle_job
            cancel_db
                .write(|c| Ok(c.execute("UPDATE lab_runs SET status = 'cancelled', phase = 'abgebrochen', finished_at = ? WHERE run_id = ?", rusqlite::params![now(), id])?))
                .unwrap();
        });
        // cfg: short job timeout so even if the cancel raced, the loop still settles
        let engine: Arc<dyn Engine> = fake.clone();
        process(&db, &dir, &engine, &cfg(), reload_row(&db, id)).await;
        cancel.await.unwrap();
        let r = row(&db, id);
        assert_eq!(r["status"], "cancelled", "worker must not write over a cancelled row");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── queue mode (ZWERK_LAB_QUEUE=on) against the real pure scheduler ────────────────────────────

    fn qcfg() -> Config {
        Config { queue: true, ..cfg() }
    }

    async fn run_q(db: &Arc<Db>, data: &Path, fake: &Arc<Fake>, id: i64) {
        let engine: Arc<dyn Engine> = fake.clone();
        process(db, data, &engine, &qcfg(), reload_row(db, id)).await;
    }

    #[tokio::test]
    async fn queue_grant_runs_without_own_unload_and_reports_done() {
        let (db, dir, sha) = setup("qgrant");
        let fake = Fake::new(HistoryMode::OkAfter).with_queue();
        let id = seed(&db, &sha, "pending", 0);
        run_q(&db, &dir, &fake, id).await;
        assert_eq!(row(&db, id)["status"], "done");
        assert_eq!(fake.unload_calls.load(Ordering::SeqCst), 0, "granted run must not POST /_gate/unload itself");
        let items = fake.q_items();
        assert_eq!(items.len(), 1);
        let j = &items[0];
        assert_eq!((j.kind, j.state), (tower_queue::Kind::Job, tower_queue::State::Done));
        assert_eq!(j.steps[0], job_needs(false), "cold run claims gpu0 + ram + lanes gpu and llm");
        assert_eq!(j.steps[0].lanes, vec!["gpu".to_string(), "llm".to_string()]);
        assert_eq!(j.meta.as_ref().and_then(|m| m["origin"].as_str()), Some(ORIGIN), "the Jobs table shows where the run came from");
        assert_eq!(j.steps[0].devices.get("gpu0"), Some(&NEED_GPU0_MIB));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn queue_model_hook_replaces_own_unload() {
        let (db, dir, sha) = setup("qhook");
        let fake = Fake::new(HistoryMode::OkAfter).with_queue();
        fake.model.store(true, Ordering::SeqCst); // chat model loaded
        let id = seed(&db, &sha, "pending", 0);
        run_q(&db, &dir, &fake, id).await;
        assert_eq!(row(&db, id)["status"], "done");
        assert_eq!(fake.unload_calls.load(Ordering::SeqCst), 0, "the daemon's hook unloads, not the worker");
        assert_eq!(fake.hooks_fired.load(Ordering::SeqCst), 1, "model lease hook fired once");
        let items = fake.q_items();
        let lease = items.iter().find(|i| i.kind == tower_queue::Kind::Lease).expect("proxy lease");
        assert_eq!(lease.holder.as_deref(), Some(MODEL_HOLDER));
        assert_eq!(lease.meta.as_ref().and_then(|m| m["origin"].as_str()), Some(ORIGIN), "the proxy lease names its source too");
        assert!(lease.hook.as_ref().unwrap().url.ends_with("/_gate/unload?wait=100"));
        assert_eq!((lease.state, lease.reason.as_deref()), (tower_queue::State::Done, Some("released by hook")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn queue_unreachable_falls_back_to_todays_path() {
        let (db, dir, sha) = setup("qdown");
        let fake = Fake::new(HistoryMode::OkAfter); // no queue: every q_* is Unreachable
        let id = seed(&db, &sha, "pending", 0);
        run_q(&db, &dir, &fake, id).await;
        assert_eq!(row(&db, id)["status"], "done");
        assert_eq!(fake.unload_calls.load(Ordering::SeqCst), 1, "fallback = own model unload as before");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn queue_waits_behind_holder_and_cancel_cancels_the_job() {
        let (db, dir, sha) = setup("qwait");
        let fake = Fake::new(HistoryMode::OkAfter).with_queue();
        // someone else holds lane gpu (no hook) → the run waits
        {
            let mut g = fake.queue.lock().unwrap();
            let s = g.as_mut().unwrap();
            s.acquire(tower_queue::NewLease { holder: "x".into(), needs: job_needs(true), ..Default::default() }, ms()).unwrap();
            s.tick(ms());
        }
        let id = seed(&db, &sha, "pending", 0);
        let cdb = db.clone();
        let cancel = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            cdb.write(|c| Ok(c.execute("UPDATE lab_runs SET status = 'cancelled' WHERE run_id = ?", [id])?)).unwrap();
        });
        run_q(&db, &dir, &fake, id).await;
        cancel.await.unwrap();
        assert_eq!(row(&db, id)["status"], "cancelled");
        let job = fake.q_items().into_iter().find(|i| i.kind == tower_queue::Kind::Job).unwrap();
        assert_eq!(job.state, tower_queue::State::Cancelled, "the queue job follows the row");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn queue_renews_while_running_and_reports_failure() {
        let (db, dir, sha) = setup("qrenew");
        let fake = Fake::new(HistoryMode::Oom).with_queue();
        fake.sleep_ms.store(8, Ordering::SeqCst);
        let id = seed(&db, &sha, "pending", 1); // second attempt: OOM errors the row
        run_q(&db, &dir, &fake, id).await;
        assert_eq!(row(&db, id)["status"], "error");
        assert!(fake.renews.load(Ordering::SeqCst) >= 1, "running job renewed at least once");
        let job = fake.q_item(1);
        assert_eq!(job.state, tower_queue::State::Failed);
        assert!(job.reason.unwrap().to_lowercase().contains("out of memory"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn queue_warm_engine_claims_only_the_lane() {
        let (db, dir, sha) = setup("qwarm");
        let fake = Fake::new(HistoryMode::OkAfter).with_queue();
        fake.active.store(true, Ordering::SeqCst);
        let id = seed(&db, &sha, "pending", 0);
        run_q(&db, &dir, &fake, id).await;
        assert_eq!(row(&db, id)["status"], "done");
        assert_eq!(fake.q_item(1).steps[0], job_needs(true));
        assert!(job_needs(true).devices.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn idle_loop_stops_unit_after_idle_window() {
        crate::test_init();
        let (db, dir, _sha) = setup("idle");
        let fake = Fake::new(HistoryMode::Empty);
        fake.active.store(true, Ordering::SeqCst);
        let c = Config { idle_stop: Duration::from_millis(20), ..cfg() };
        let db2: Arc<Db> = db.clone();
        let fake2: Arc<dyn Engine> = fake.clone();
        let loop_dir = dir.clone();
        let loop_task = tokio::spawn(async move {
            run_loop(db2, loop_dir, fake2, c).await;
        });
        tokio::time::sleep(Duration::from_millis(120)).await;
        loop_task.abort();
        assert!(fake.stopped.load(Ordering::SeqCst), "unit stopped after the idle window");
        assert!(crate::runs::worker_alive(&db).unwrap(), "the loop keeps the heartbeat fresh");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// END-TO-END: the real Process path against a REAL Blender and a REAL `.glb`. Gated: set
    /// `TW_LAB_E2E_GLB` to a model file (and optionally `TW_LAB_E2E_DIR` to a scratch data dir);
    /// without the var the test is a no-op so the suite stays offline and fast. It drives the compiled
    /// worker path — `enqueue` → `process` → `process_local` → Blender — never rig.py directly.
    #[tokio::test]
    async fn factorize_process_path_against_real_blender() {
        let Ok(glb) = std::env::var("TW_LAB_E2E_GLB") else {
            eprintln!("TW_LAB_E2E_GLB unset — skipping the real-Blender factorize proof");
            return;
        };
        crate::test_init();
        let dir = std::env::var_os("TW_LAB_E2E_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join(format!("zwerk-lab-factorize-e2e-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Db::open(&dir.join("zwerk.db")).unwrap());

        // store the real model under a fixed sha and register it in `files` (as the upload route would)
        let bytes = std::fs::read(&glb).unwrap();
        let sha = format!("e2efactorize{}", "0".repeat(64 - "e2efactorize".len()));
        let store = Store::new(&dir);
        let mpath = store.original_path(&sha, "glb");
        std::fs::create_dir_all(mpath.parent().unwrap()).unwrap();
        std::fs::write(&mpath, &bytes).unwrap();
        db.write(|c| {
            Ok(c.execute(
                "INSERT INTO files (sha256, ext, mime, bytes, created_at) VALUES (?, 'glb', 'model/gltf-binary', ?, ?)",
                rusqlite::params![sha, bytes.len() as i64, now()],
            )?)
        })
        .unwrap();

        // enqueue through the real, validated path (a Process tool: no Klein prompt)
        let req = crate::runs::NewRun {
            artikel_no: 0,
            tool: "factorize".into(),
            upload_sha: Some(sha.clone()),
            directions: Some(1),
            target_px: Some(256),
            post: Some("off".into()),
            app: Some("triebwerk".into()),
            ..Default::default()
        };
        let (id, _) = crate::runs::enqueue(&db, &req, "e2e").unwrap();

        // the engine must stay untouched: the Process path uses none of it
        let fake = Fake::new(HistoryMode::Empty);
        let engine: Arc<dyn Engine> = fake.clone();
        process(&db, &dir, &engine, &cfg(), reload_row(&db, id)).await;

        let r = row(&db, id);
        println!("PROOF run row = {}", serde_json::to_string_pretty(&r).unwrap());
        let run_dir = dir.join("lab").join("runs").join(id.to_string());
        println!("PROOF run dir {}:", run_dir.display());
        if let Ok(rd) = std::fs::read_dir(&run_dir) {
            for e in rd.flatten() {
                let m = e.metadata().unwrap();
                println!("  {} ({} bytes)", e.path().display(), m.len());
            }
        }
        println!(
            "PROOF engine untouched: unload_calls={} unit_stopped={} comfy_polls={}",
            fake.unload_calls.load(Ordering::SeqCst),
            fake.stopped.load(Ordering::SeqCst),
            fake.polls.load(Ordering::SeqCst)
        );

        assert_eq!(r["status"], "done", "run did not finish: {r}");
        assert_eq!(r["phase"], "done", "the Blender path reports its phases in English (ADR 0018)");
        let out = r["output_path"].as_str().unwrap();
        assert!(out.ends_with("preview.png"), "output_path points at preview.png: {out}");
        assert!(std::path::Path::new(out).exists(), "preview.png exists");
        assert!(run_dir.join("frame_0.png").exists(), "the direction frame was written");
        assert!(run_dir.join("sheet.png").exists(), "the sprite sheet was written");
        assert!(run_dir.join("job.json").exists());
        assert!(run_dir.join("rig.py").exists(), "the rig was embedded, not referenced from the repo");
        assert!(r["outputs"]["frames"].is_array(), "outputs.frames recorded on the row");
        assert_eq!(r["outputs"]["sheet"], "sheet.png");
        // ComfyUI / the local model were never involved
        assert_eq!(fake.unload_calls.load(Ordering::SeqCst), 0, "no model unload");
        assert!(!fake.stopped.load(Ordering::SeqCst), "the ComfyUI unit was never started/stopped");
        assert_eq!(fake.polls.load(Ordering::SeqCst), 0, "no ComfyUI /history polling");
        // keep the scratch dir for inspection (TW_LAB_E2E_DIR); clean only the shared temp default
        if std::env::var_os("TW_LAB_E2E_DIR").is_none() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
