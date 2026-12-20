//! Threads on disk, in one SQLite database under the settings folder, so they
//! come back after a restart. The live connection isn't saved; a thread keeps
//! its agent's session id and reopens that session when next shown.
//!
//! At startup only what the thread list needs is read: titles, states, times.
//! A thread's blocks are read when it's opened, and dropped again once it has
//! been put away for a while. Saving writes each thread's details and only the
//! blocks that changed since the last save, in one transaction, off the main
//! thread. What was said each way is also kept in a full-text index, for
//! searching threads by what's in them.
use crate::{
    agent::{LimitStatus, RateLimit, Step, Tokens},
    missions::{self, Mission},
    model::{Block, Project, Thread, ThreadState, TurnRecord},
    settings::{self, AgentSpec},
};
use rusqlite::{Connection, params};

mod legacy;
mod migrations;
use serde::{Deserialize, Serialize};
use std::{
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// A block's row in the text index: its thread's id, shifted, plus its place.
/// Rows are found and replaced by this, without scanning the index.
const SEQ_BITS: i64 = 24;
fn text_row(thread: i64, seq: i64) -> i64 {
    (thread << SEQ_BITS) | seq
}

/// The database, open for the main thread's reads, with a second connection
/// that saves run on.
pub struct Store {
    path: PathBuf,
    read: Connection,
    writer: Arc<Mutex<Connection>>,
    /// The id the next saved thread gets.
    next_id: i64,
    /// Usage limit readings since the last save, and the last of each written,
    /// so only changes are kept.
    limits: Vec<LimitRow>,
    last_limits: std::collections::HashMap<(String, String), LimitRow>,
}

/// One reading of a usage limit.
#[derive(Clone, Debug, PartialEq)]
pub struct LimitRow {
    /// Unix ms.
    pub at: i64,
    pub agent: String,
    pub window: String,
    pub status: String,
    pub used: Option<f64>,
    /// Unix seconds.
    pub resets_at: Option<i64>,
}

fn connect(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;")?;
    Ok(conn)
}

/// Where a project's threads are filed.
fn project_key(project: &Project) -> String {
    project.key()
}

/// A saved thread's blocks as read, with the hashes saves compare against.
pub struct LoadedBlocks {
    saved: Vec<u64>,
    blocks: Vec<Block>,
}

fn read_blocks(conn: &Connection, id: i64) -> rusqlite::Result<LoadedBlocks> {
    let mut query = conn.prepare_cached("SELECT body FROM blocks WHERE thread = ?1 ORDER BY seq")?;
    let bodies = query.query_map([id], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
    Ok(LoadedBlocks {
        saved: bodies.iter().map(|b| hash(b)).collect(),
        blocks: bodies
            .iter()
            // A block this build can't read takes its place as a notice; it's
            // written back as that, the rest of the thread still readable.
            .map(|b| serde_json::from_str(b).unwrap_or_else(|_| Block::Notice("Part of this thread couldn't be read.".into())))
            .collect(),
    })
}

/// Give `thread` the blocks read for it, if it still lacks them. Blocks added
/// while they were being read (an agent's first events) follow them.
pub fn fill_blocks(thread: &mut Thread, loaded: LoadedBlocks) {
    if !thread.unloaded {
        return;
    }
    let mut blocks = loaded.blocks;
    blocks.append(&mut thread.blocks);
    thread.blocks = blocks;
    thread.saved = loaded.saved;
    thread.unloaded = false;
}

fn hash(body: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    body.hash(&mut h);
    h.finish()
}

/// The text a block adds to the index: what was said each way, leaving out
/// tool output and the agent's private reasoning.
fn said(block: &Block) -> Option<&str> {
    match block {
        Block::User(m) => Some(&m.text),
        Block::Text(t) => Some(t),
        _ => None,
    }
}

impl Store {
    /// The database in the settings folder, made and filled from the old
    /// thread files the first time.
    pub fn open() -> Option<Store> {
        let dir = settings::dir()?;
        match Store::open_in(&dir) {
            Ok(store) => Some(store),
            Err(e) => {
                eprintln!("chat: can't open the thread database in {}: {e}", dir.display());
                None
            }
        }
    }

    pub(crate) fn open_in(dir: &Path) -> rusqlite::Result<Store> {
        std::fs::create_dir_all(dir).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        let path = dir.join("chat.db");
        let mut writer = connect(&path)?;
        let mut imported = Vec::new();
        migrations::run(&mut writer, migrations::MIGRATIONS, |name, tx| {
            // The first database is filled from the old thread files.
            if name == migrations::MIGRATIONS[0].0 {
                imported = legacy::import_json(tx, &dir.join("threads"))?;
            }
            if name.ends_with("_backfill_turns") {
                legacy::backfill_turns(tx)?;
            }
            Ok(())
        })?;
        // Kept, renamed, in case anything went wrong; not read again.
        for file in imported {
            let _ = std::fs::rename(&file, file.with_extension("json.old"));
        }
        // ChatGPT history no thread goes by any more: one handed to another
        // agent started a new session there. Nothing is running yet to miss it.
        writer.execute("DELETE FROM chatgpt_sessions WHERE session NOT IN (SELECT session FROM threads WHERE session IS NOT NULL)", [])?;
        // Past any thread a turn still names, so a new thread doesn't take a deleted one's turns.
        let next_id = writer.query_row(
            "SELECT max(coalesce((SELECT max(id) FROM threads), 0), coalesce((SELECT max(thread) FROM turns), 0)) + 1",
            [],
            |r| r.get(0),
        )?;
        Ok(Store {
            read: connect(&path)?,
            writer: Arc::new(Mutex::new(writer)),
            path,
            next_id,
            limits: Vec::new(),
            last_limits: Default::default(),
        })
    }

    /// Agents were renamed (old name, then new): what is kept by agent name
    /// follows, so a thread and its usage stay with the agent they were
    /// made with. A name some agent still goes by is left alone: its rows
    /// are that agent's.
    pub fn rename_agents(&self, renames: &[(String, String)], agents: &[AgentSpec]) {
        let writer = self.writer.lock().unwrap();
        for (old, new) in renames.iter().filter(|(old, _)| !agents.iter().any(|a| &a.name == old)) {
            for table in ["threads", "turns", "limits"] {
                if let Err(e) = writer.execute(&format!("UPDATE {table} SET agent = ?2 WHERE agent = ?1"), params![old, new]) {
                    eprintln!("chat: couldn't rename an agent in {table}: {e}");
                }
            }
        }
    }

    /// The project's saved threads, numbered from `next_id`, without their
    /// blocks. A thread cut off by quitting mid-turn is read whole and put
    /// to rest, so it doesn't show as still working.
    pub fn load(&self, project: &Project, agents: &[AgentSpec], default_agent: usize, next_id: &mut usize) -> Vec<Thread> {
        let rows = self.read_threads(&project_key(project));
        let rows = match rows {
            Ok(rows) => rows,
            Err(e) => {
                eprintln!("chat: can't read threads: {e}");
                return Vec::new();
            }
        };
        rows.into_iter()
            .map(|row| {
                *next_id += 1;
                let mut thread = Thread::new(*next_id, agent_of(agents, &row.agent, row.session.as_deref()).unwrap_or(default_agent));
                thread.stored = Some(row.id);
                thread.unloaded = true;
                thread.title = row.title.into();
                thread.state = row.state;
                thread.unread = row.unread;
                thread.session_id = row.session;
                thread.linked_session = row.linked_session;
                thread.picks = row.picks;
                thread.worktrees = row.worktrees;
                thread.plan = row.plan;
                thread.usage = row.usage;
                thread.cost = row.cost;
                thread.spent_tokens = row.tokens;
                thread.turn_began = row.turn_began;
                thread.created_at = row.created_at;
                thread.active_at = row.active_at;
                thread.parent = row.parent;
                thread.root = row.root;
                thread.hidden = row.hidden;
                thread.last_mode = row.last_mode;
                thread.queued = row.queued.into();
                if thread.state.busy() {
                    self.load_blocks(&mut thread);
                    thread.settle(Some(row.saved_at));
                }
                thread
            })
            .collect()
    }

    fn read_threads(&self, project: &str) -> rusqlite::Result<Vec<ThreadRow>> {
        let mut query = self.read.prepare_cached(
            "SELECT t.id, title, t.agent, state, unread, session, picks, worktrees, plan, usage, t.cost,
                    turn_began, created_at, active_at, saved_at, parent, root, hidden, last_mode, queued,
                    coalesce(sum(u.input), 0), coalesce(sum(u.output), 0),
                    coalesce(sum(u.cache_read), 0), coalesce(sum(u.cache_write), 0), linked_session
             FROM threads t JOIN projects p ON p.id = t.project
             LEFT JOIN turns u ON u.thread = t.id
             WHERE p.path = ?1 GROUP BY t.id ORDER BY t.position",
        )?;
        let rows = query.query_map([project], |r| {
            let json = |i: usize| r.get::<_, Option<String>>(i);
            let count = |i| r.get::<_, i64>(i).map(|n| n.max(0) as u64);
            Ok(ThreadRow {
                id: r.get(0)?,
                title: r.get(1)?,
                agent: r.get(2)?,
                state: parse(json(3)?).unwrap_or(ThreadState::Idle),
                unread: r.get(4)?,
                session: r.get(5)?,
                picks: parse(json(6)?).unwrap_or_default(),
                worktrees: parse(json(7)?).unwrap_or_default(),
                plan: parse(json(8)?).unwrap_or_default(),
                usage: parse(json(9)?),
                cost: parse(json(10)?),
                turn_began: r.get(11)?,
                created_at: r.get(12)?,
                active_at: r.get(13)?,
                saved_at: r.get(14)?,
                parent: r.get(15)?,
                root: r.get(16)?,
                hidden: r.get(17)?,
                last_mode: r.get(18)?,
                queued: parse(json(19)?).unwrap_or_default(),
                tokens: Tokens { input: count(20)?, output: count(21)?, cache_read: count(22)?, cache_write: count(23)? },
                linked_session: r.get(24)?,
            })
        })?;
        rows.collect()
    }

    /// Read a saved thread's blocks back in, if they aren't already.
    pub fn load_blocks(&self, thread: &mut Thread) {
        let Some(id) = thread.stored.filter(|_| thread.unloaded) else { return };
        match read_blocks(&self.read, id) {
            Ok(loaded) => fill_blocks(thread, loaded),
            // Left unloaded: a save won't write over what couldn't be read.
            Err(e) => eprintln!("chat: can't read thread {id}: {e}"),
        }
    }

    /// Read a saved thread's blocks off the UI thread: a job to run in the
    /// background, on a connection of its own, whose result goes to
    /// [`fill_blocks`]. `None` when there's nothing to read.
    pub fn blocks_reader(&self, thread: &Thread) -> Option<impl FnOnce() -> Option<LoadedBlocks> + Send + 'static> {
        let id = thread.stored.filter(|_| thread.unloaded)?;
        let path = self.path.clone();
        Some(move || match connect(&path).and_then(|conn| read_blocks(&conn, id)) {
            Ok(loaded) => Some(loaded),
            Err(e) => {
                eprintln!("chat: can't read thread {id}: {e}");
                None
            }
        })
    }

    /// A row id for a thread before its first save, for a tool that has to
    /// name the thread at once (`thread_launch`, `delegate_task`).
    pub fn reserve_id(&mut self) -> i64 {
        self.next_id += 1;
        self.next_id - 1
    }
    /// What a save has to write for these projects, worked out on the main
    /// thread: every thread's details, and the blocks that changed since the
    /// last save. The threads are marked saved as of now.
    pub fn plan(&mut self, projects: &mut [Project], agents: &[AgentSpec]) -> Plan {
        let now = crate::model::now_ms();
        let projects = projects
            .iter_mut()
            .map(|project| {
                let key = project_key(project);
                let threads = project
                    .threads
                    .iter_mut()
                    .filter(|t| !t.is_blank())
                    .enumerate()
                    .map(|(position, t)| {
                        let id = *t.stored.get_or_insert_with(|| {
                            self.next_id += 1;
                            self.next_id - 1
                        });
                        let blocks = (!t.unloaded).then(|| changed_blocks(t));
                        ThreadPlan {
                            id,
                            position: position as i64,
                            title: t.title.to_string(),
                            agent: agents.get(t.agent).map_or("", |a| a.name.as_str()).to_string(),
                            state: json(&t.state),
                            unread: t.unread,
                            session: t.session_id.clone(),
                            picks: json(&t.current_picks()),
                            worktrees: json(&t.worktrees),
                            plan: json(&t.plan),
                            usage: t.usage.map(|u| json(&u)),
                            cost: t.cost.as_ref().map(json),
                            turn_began: t.turn_began,
                            created_at: t.created_at,
                            active_at: t.active_at,
                            links: Some(LinkPlan {
                                parent: t.parent,
                                root: t.root,
                                hidden: t.hidden,
                                linked_session: t.linked_session,
                                last_mode: t.last_mode.clone(),
                                queued: json(&t.queued),
                            }),
                            blocks,
                            turns: std::mem::take(&mut t.finished),
                        }
                    })
                    .collect();
                ProjectPlan { key, threads }
            })
            .collect();
        Plan { saved_at: now, projects, limits: std::mem::take(&mut self.limits), tasks: Vec::new() }
    }

    /// Keep an agent's usage limit readings for the next save, those that changed.
    pub fn note_limits(&mut self, agent: &str, limits: &[RateLimit]) {
        let at = crate::model::now_ms();
        for limit in limits {
            let row = LimitRow {
                at,
                agent: agent.to_string(),
                window: limit.window.clone(),
                status: match limit.status {
                    LimitStatus::Allowed => "allowed",
                    LimitStatus::Warning => "warning",
                    LimitStatus::Rejected => "rejected",
                }
                .into(),
                used: limit.used.map(|u| (u * 10.).round() / 10.),
                resets_at: limit.resets_at,
            };
            let key = (row.agent.clone(), row.window.clone());
            let same = self.last_limits.get(&key).is_some_and(|l| (&l.status, l.used, l.resets_at) == (&row.status, row.used, row.resets_at));
            if !same {
                self.last_limits.insert(key, row.clone());
                self.limits.push(row);
            }
        }
    }

    /// The connection saves are written on, to hand to a background thread.
    pub fn writer(&self) -> Arc<Mutex<Connection>> {
        self.writer.clone()
    }

    /// Where the database is, for a search to open its own connection.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Where native OpenAI sessions keep what they sent and were told. The
    /// tables are named for the sign-in, as they were first made.
    pub fn chatgpt_history(&self) -> Arc<dyn crate::chatgpt::HistoryStore> {
        Arc::new(ChatgptHistory(self.writer.clone()))
    }

    /// Every saved hand-off, oldest first.
    pub fn load_tasks(&self) -> Vec<crate::task::Task> {
        read_tasks(&self.read).unwrap_or_else(|e| {
            eprintln!("chat: couldn't read tasks: {e}");
            Vec::new()
        })
    }

    /// Recent missions, newest first: enough for the one under way and the streak.
    pub fn load_missions(&self) -> Vec<Mission> {
        read_missions(&self.read).unwrap_or_else(|e| {
            eprintln!("chat: couldn't read missions: {e}");
            Vec::new()
        })
    }
}

fn read_tasks(conn: &Connection) -> rusqlite::Result<Vec<crate::task::Task>> {
    use crate::task::{Delivery, Task, TaskStatus, role_from};
    let mut query = conn.prepare("SELECT id, parent, child, prompt, role, status, result, delivery, created_at, ended_at FROM tasks ORDER BY id")?;
    let rows = query.query_map([], |r| {
        let (role, status, delivery): (String, String, String) = (r.get(4)?, r.get(5)?, r.get(7)?);
        Ok(Task {
            id: r.get(0)?,
            parent: r.get(1)?,
            child: r.get(2)?,
            prompt: r.get(3)?,
            role: role_from(&role),
            status: TaskStatus::parse(&status).unwrap_or(TaskStatus::Stopped),
            result: r.get(6)?,
            delivery: Delivery::parse(&delivery).unwrap_or(Delivery::Owed),
            created_at: r.get(8)?,
            ended_at: r.get(9)?,
        })
    })?;
    rows.collect()
}

/// Missions read back, at most; a streak longer than this is counted as this.
const MISSIONS_READ: i64 = 500;

fn read_missions(conn: &Connection) -> rusqlite::Result<Vec<Mission>> {
    let mut query = conn.prepare(
        "SELECT id, pin, phase, wait_turns, turns_left, tries, guess, solved, created_at, ended_at
         FROM missions WHERE kind = 'pin' ORDER BY id DESC LIMIT ?1",
    )?;
    let rows = query.query_map([MISSIONS_READ], |r| {
        Ok(missions::Saved {
            id: r.get(0)?,
            pin: r.get(1)?,
            phase: r.get(2)?,
            wait_turns: r.get(3)?,
            turns_left: r.get(4)?,
            tries: r.get(5)?,
            guess: r.get(6)?,
            solved: r.get(7)?,
            created_at: r.get(8)?,
            ended_at: r.get(9)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        // Rows this build can't make sense of are left out.
        out.extend(Mission::from_saved(row?));
    }
    Ok(out)
}

/// Write `mission` as it stands, over what was there.
pub fn write_mission(conn: &Mutex<Connection>, mission: &Mission) -> rusqlite::Result<()> {
    let conn = conn.lock().unwrap_or_else(|e| e.into_inner());
    let m = mission.row();
    conn.execute(
        "INSERT OR REPLACE INTO missions (id, kind, pin, phase, wait_turns, turns_left, tries, guess, solved, created_at, ended_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![m.id, m.kind, m.pin, m.phase, m.wait_turns, m.turns_left, m.tries, m.guess, m.solved, m.created_at, m.ended_at],
    )?;
    Ok(())
}

/// The blocks of `thread` that differ from what was last saved, and how many
/// there are now; the saved hashes move up to match.
fn changed_blocks(thread: &mut Thread) -> BlockChanges {
    let mut writes = Vec::new();
    let mut saved = Vec::with_capacity(thread.blocks.len());
    for (seq, block) in thread.blocks.iter().enumerate() {
        let Ok(body) = serde_json::to_string(block) else { continue };
        let h = hash(&body);
        if thread.saved.get(seq) != Some(&h) {
            writes.push(BlockWrite { seq: seq as i64, text: said(block).map(str::to_string), body });
        }
        saved.push(h);
    }
    thread.saved = saved;
    BlockChanges { len: thread.blocks.len() as i64, writes }
}

fn json<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

fn parse<T: for<'de> Deserialize<'de>>(text: Option<String>) -> Option<T> {
    serde_json::from_str(&text?).ok()
}

struct ThreadRow {
    id: i64,
    title: String,
    agent: String,
    state: ThreadState,
    unread: bool,
    session: Option<String>,
    picks: Vec<(String, String)>,
    worktrees: std::collections::BTreeMap<PathBuf, PathBuf>,
    plan: Vec<(Step, String)>,
    usage: Option<(u64, u64)>,
    cost: Option<(f64, String)>,
    turn_began: Option<i64>,
    created_at: Option<i64>,
    active_at: Option<i64>,
    saved_at: i64,
    parent: Option<i64>,
    root: Option<i64>,
    hidden: bool,
    last_mode: Option<String>,
    queued: Vec<crate::model::QueuedMessage>,
    tokens: Tokens,
    linked_session: bool,
}

/// Everything one save writes. Plain data, so it can cross to the thread that
/// writes it.
pub struct Plan {
    saved_at: i64,
    projects: Vec<ProjectPlan>,
    limits: Vec<LimitRow>,
    /// Hand-offs as they stand, written after their threads.
    pub tasks: Vec<crate::task::Task>,
}
impl Plan {
    /// The threads this save writes no blocks for: what they hold is already
    /// saved, so they can be let go of without waiting on the write.
    pub fn untouched(&self) -> std::collections::HashSet<i64> {
        self.projects
            .iter()
            .flat_map(|p| &p.threads)
            .filter(|t| t.blocks.as_ref().is_some_and(|b| b.writes.is_empty()))
            .map(|t| t.id)
            .collect()
    }
}
struct ProjectPlan {
    key: String,
    threads: Vec<ThreadPlan>,
}
struct ThreadPlan {
    id: i64,
    position: i64,
    title: String,
    agent: String,
    state: String,
    unread: bool,
    session: Option<String>,
    picks: String,
    worktrees: String,
    plan: String,
    usage: Option<String>,
    cost: Option<String>,
    turn_began: Option<i64>,
    created_at: Option<i64>,
    active_at: Option<i64>,
    /// `None` for threads imported from before these columns existed.
    links: Option<LinkPlan>,
    /// `None` for a thread whose blocks aren't read in: they stay as they are.
    blocks: Option<BlockChanges>,
    /// Turns finished since the last save.
    turns: Vec<TurnRecord>,
}
/// What a save writes of a thread's ties to others (see the thread_links migration).
struct LinkPlan {
    parent: Option<i64>,
    root: Option<i64>,
    hidden: bool,
    linked_session: bool,
    last_mode: Option<String>,
    queued: String,
}
struct BlockChanges {
    /// How many blocks the thread has; saved ones past this go.
    len: i64,
    writes: Vec<BlockWrite>,
}
struct BlockWrite {
    seq: i64,
    body: String,
    /// What it adds to the text index, if anything.
    text: Option<String>,
}

/// The agent a saved thread was made with: the one of that name, or, when
/// no agent goes by it any more, the native provider if the thread is one
/// of its own. A thread of the native provider is told by its session id,
/// or by a name only that provider was ever listed under, so one saved
/// before the provider was renamed is never handed to some other agent.
fn agent_of(agents: &[AgentSpec], name: &str, session: Option<&str>) -> Option<usize> {
    agents.iter().position(|a| a.name == name).or_else(|| {
        let native = session.is_some_and(|id| id.starts_with("chatgpt-")) || crate::chatgpt::FORMER_AGENT_NAMES.contains(&name);
        agents.iter().position(AgentSpec::is_chatgpt).filter(|_| native)
    })
}

/// A native OpenAI session's turns, in the `chatgpt_*` tables: what was sent
/// to the model and what it answered, which is not always what the transcript
/// shows (a message's mentions and attachments are spelled out for the model).
struct ChatgptHistory(Arc<Mutex<Connection>>);

impl crate::chatgpt::HistoryStore for ChatgptHistory {
    fn load(&self, session: &str) -> anyhow::Result<crate::chatgpt::Saved> {
        use rusqlite::OptionalExtension;
        let conn = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let profile = conn.query_row("SELECT profile FROM chatgpt_sessions WHERE session = ?1", [session], |r| r.get(0)).optional()?;
        let mut query = conn.prepare_cached("SELECT body FROM chatgpt_items WHERE session = ?1 ORDER BY seq")?;
        let bodies = query.query_map([session], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        let items = bodies.iter().map(|body| serde_json::from_str(body)).collect::<Result<_, _>>()?;
        Ok(crate::chatgpt::Saved { profile, items })
    }

    fn append(&self, session: &str, profile: &str, from: usize, items: &[crate::chatgpt::Item]) -> anyhow::Result<()> {
        let mut conn = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO chatgpt_sessions (session, profile) VALUES (?1, ?2) ON CONFLICT(session) DO UPDATE SET profile = excluded.profile",
            params![session, profile],
        )?;
        // Whatever was past `from` is replaced, so writing a turn twice keeps it once.
        tx.execute("DELETE FROM chatgpt_items WHERE session = ?1 AND seq >= ?2", params![session, from as i64])?;
        for (i, item) in items.iter().enumerate() {
            tx.prepare_cached("INSERT INTO chatgpt_items (session, seq, body) VALUES (?1, ?2, ?3)")?
                .execute(params![session, (from + i) as i64, serde_json::to_string(item)?])?;
        }
        tx.commit()?;
        Ok(())
    }
}

/// Write a save's plan, all of it or none. Threads of these projects that
/// aren't in it any more go, with their blocks.
pub fn write(conn: &Mutex<Connection>, plan: &Plan) -> rusqlite::Result<()> {
    let mut conn = conn.lock().unwrap_or_else(|e| e.into_inner());
    let tx = conn.transaction()?;
    for project in &plan.projects {
        tx.execute("INSERT INTO projects (path) VALUES (?1) ON CONFLICT(path) DO NOTHING", [&project.key])?;
        let project_id: i64 = tx.query_row("SELECT id FROM projects WHERE path = ?1", [&project.key], |r| r.get(0))?;
        // Gone from the list: forget them.
        let keep: std::collections::HashSet<i64> = project.threads.iter().map(|t| t.id).collect();
        let stored: Vec<i64> = {
            let mut query = tx.prepare_cached("SELECT id FROM threads WHERE project = ?1")?;
            let rows = query.query_map([project_id], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for id in stored.into_iter().filter(|id| !keep.contains(id)) {
            tx.execute("DELETE FROM block_text WHERE rowid BETWEEN ?1 AND ?2", [text_row(id, 0), text_row(id + 1, 0) - 1])?;
            // What a ChatGPT thread sent goes with it; its items follow their session.
            tx.execute("DELETE FROM chatgpt_sessions WHERE session = (SELECT session FROM threads WHERE id = ?1)", [id])?;
            tx.execute("DELETE FROM threads WHERE id = ?1", [id])?;
        }
        for t in &project.threads {
            write_thread(&tx, project_id, t, plan.saved_at)?;
            for turn in &t.turns {
                write_turn(&tx, t.id, &project.key, &t.agent, turn)?;
            }
        }
    }
    for t in &plan.tasks {
        // Only while both its threads are saved: a deleted thread takes its tasks with it.
        tx.prepare_cached(
            "INSERT INTO tasks (id, parent, child, prompt, role, status, result, delivery, created_at, ended_at)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10
             WHERE EXISTS (SELECT 1 FROM threads WHERE id = ?2) AND EXISTS (SELECT 1 FROM threads WHERE id = ?3)
             ON CONFLICT(id) DO UPDATE SET status = excluded.status, result = excluded.result,
                delivery = excluded.delivery, ended_at = excluded.ended_at",
        )?
        .execute(params![t.id, t.parent, t.child, t.prompt, t.role.name(), t.status.as_str(), t.result, t.delivery.as_str(), t.created_at, t.ended_at])?;
    }
    for l in &plan.limits {
        tx.prepare_cached("INSERT INTO limits (at, agent, window, status, used, resets_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)")?
            .execute(params![l.at, l.agent, l.window, l.status, l.used, l.resets_at])?;
    }
    tx.commit()
}

fn write_turn(tx: &rusqlite::Transaction, thread: i64, project: &str, agent: &str, t: &TurnRecord) -> rusqlite::Result<()> {
    tx.prepare_cached(
        "INSERT INTO turns (thread, project, agent, started_at, ended_at, input, output, cache_read, cache_write,
                            cost, currency, adds, dels, files, allowed, denied, stop, rebuilt)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
    )?
    .execute(params![
        thread, project, agent, t.started_at, t.ended_at, t.tokens.input as i64, t.tokens.output as i64,
        t.tokens.cache_read as i64, t.tokens.cache_write as i64, t.cost, t.currency, t.adds as i64, t.dels as i64,
        t.files as i64, t.allowed, t.denied, t.stop, t.rebuilt
    ])?;
    let turn = tx.last_insert_rowid();
    for (model, n) in &t.models {
        tx.prepare_cached(
            "INSERT INTO turn_models (turn, model, input, output, cache_read, cache_write) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT DO UPDATE SET input = input + excluded.input, output = output + excluded.output,
                cache_read = cache_read + excluded.cache_read, cache_write = cache_write + excluded.cache_write",
        )?
        .execute(params![turn, model, n.input as i64, n.output as i64, n.cache_read as i64, n.cache_write as i64])?;
    }
    for (kind, calls, denied) in &t.tools {
        tx.prepare_cached("INSERT OR REPLACE INTO turn_tools (turn, kind, calls, denied) VALUES (?1, ?2, ?3, ?4)")?
            .execute(params![turn, kind, calls, denied])?;
    }
    Ok(())
}

/// Every turn and limit reading kept, for the dashboard, with the titles of
/// the threads they belong to. Opens its own connection, to run off the main thread.
pub fn history(db: &Path) -> rusqlite::Result<crate::stats::History> {
    use crate::{agent::Tokens, stats::{History, Turn}};
    let conn = Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut turns: Vec<Turn> = Vec::new();
    let mut ids: std::collections::HashMap<i64, usize> = Default::default();
    {
        let mut q = conn.prepare(
            "SELECT id, thread, project, started_at, ended_at, input, output, cache_read, cache_write, cost, currency,
                    adds, dels, files, allowed, denied, rebuilt
             FROM turns ORDER BY started_at",
        )?;
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            ids.insert(r.get(0)?, turns.len());
            turns.push(Turn {
                thread: r.get(1)?,
                project: r.get(2)?,
                started_at: r.get(3)?,
                ended_at: r.get(4)?,
                tokens: Tokens {
                    input: r.get::<_, i64>(5)? as u64,
                    output: r.get::<_, i64>(6)? as u64,
                    cache_read: r.get::<_, i64>(7)? as u64,
                    cache_write: r.get::<_, i64>(8)? as u64,
                },
                cost: r.get(9)?,
                currency: r.get(10)?,
                adds: r.get::<_, i64>(11)? as u64,
                dels: r.get::<_, i64>(12)? as u64,
                files: r.get::<_, i64>(13)? as u64,
                allowed: r.get(14)?,
                denied: r.get(15)?,
                rebuilt: r.get(16)?,
                models: Vec::new(),
                tools: Vec::new(),
            });
        }
    }
    {
        let mut q = conn.prepare("SELECT turn, model, input, output, cache_read, cache_write FROM turn_models")?;
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            if let Some(&i) = ids.get(&r.get::<_, i64>(0)?) {
                let n = |k: usize| r.get::<_, i64>(k).map(|v| v as u64);
                turns[i].models.push((r.get(1)?, Tokens { input: n(2)?, output: n(3)?, cache_read: n(4)?, cache_write: n(5)? }));
            }
        }
    }
    {
        let mut q = conn.prepare("SELECT turn, kind, calls, denied FROM turn_tools")?;
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            if let Some(&i) = ids.get(&r.get::<_, i64>(0)?) {
                turns[i].tools.push((r.get(1)?, r.get(2)?, r.get(3)?));
            }
        }
    }
    let limits = {
        let mut q = conn.prepare("SELECT at, agent, window, status, used, resets_at FROM limits ORDER BY at")?;
        let rows = q.query_map([], |r| {
            Ok(LimitRow { at: r.get(0)?, agent: r.get(1)?, window: r.get(2)?, status: r.get(3)?, used: r.get(4)?, resets_at: r.get(5)? })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let titles = {
        let mut q = conn.prepare("SELECT id, title FROM threads")?;
        let rows = q.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    Ok(History { turns, limits, titles })
}

fn write_thread(tx: &rusqlite::Transaction, project: i64, t: &ThreadPlan, saved_at: i64) -> rusqlite::Result<()> {
    tx.prepare_cached(
        "INSERT INTO threads (id, project, position, title, agent, state, unread, session, picks, worktrees,
                              plan, usage, cost, turn_began, created_at, active_at, saved_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
         ON CONFLICT(id) DO UPDATE SET
            project = excluded.project, position = excluded.position, title = excluded.title,
            agent = excluded.agent, state = excluded.state, unread = excluded.unread,
            session = excluded.session, picks = excluded.picks, worktrees = excluded.worktrees,
            plan = excluded.plan, usage = excluded.usage, cost = excluded.cost,
            turn_began = excluded.turn_began, created_at = excluded.created_at,
            active_at = excluded.active_at, saved_at = excluded.saved_at",
    )?
    .execute(params![
        t.id, project, t.position, t.title, t.agent, t.state, t.unread, t.session, t.picks, t.worktrees,
        t.plan, t.usage, t.cost, t.turn_began, t.created_at, t.active_at, saved_at
    ])?;
    // Apart from the rest: old threads are imported before these columns exist.
    if let Some(l) = &t.links {
        tx.prepare_cached("UPDATE threads SET parent = ?2, root = ?3, hidden = ?4, last_mode = ?5, queued = ?6, linked_session = ?7 WHERE id = ?1")?
            .execute(params![t.id, l.parent, l.root, l.hidden, l.last_mode, l.queued, l.linked_session])?;
    }
    let Some(blocks) = &t.blocks else { return Ok(()) };
    for block in &blocks.writes {
        tx.prepare_cached("INSERT OR REPLACE INTO blocks (thread, seq, body) VALUES (?1, ?2, ?3)")?
            .execute(params![t.id, block.seq, block.body])?;
        let row = text_row(t.id, block.seq);
        tx.prepare_cached("DELETE FROM block_text WHERE rowid = ?1")?.execute([row])?;
        if let Some(text) = &block.text {
            tx.prepare_cached("INSERT INTO block_text (rowid, text) VALUES (?1, ?2)")?.execute(params![row, text])?;
        }
    }
    tx.prepare_cached("DELETE FROM blocks WHERE thread = ?1 AND seq >= ?2")?.execute([t.id, blocks.len])?;
    tx.prepare_cached("DELETE FROM block_text WHERE rowid BETWEEN ?1 AND ?2")?
        .execute([text_row(t.id, blocks.len), text_row(t.id + 1, 0) - 1])?;
    Ok(())
}

/// The saved text of `project`'s threads that holds `needle`, ignoring case,
/// as (thread id, block, text), in order. Opens its own connection, so it can
/// run off the main thread while saves go on.
pub fn search(db: &Path, project: &str, needle: &str) -> rusqlite::Result<Vec<(i64, usize, String)>> {
    let needle = needle.trim();
    if needle.is_empty() {
        return Ok(Vec::new());
    }
    let conn = Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    // Three characters or more are looked up by trigram; shorter ones can't
    // be, so LIKE reads through the index's text instead.
    let (filter, arg) = if needle.chars().count() >= 3 {
        ("block_text MATCH ?2", format!("\"{}\"", needle.replace('"', "\"\"")))
    } else {
        let escaped = needle.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        ("text LIKE ?2 ESCAPE '\\'", format!("%{escaped}%"))
    };
    let sql = format!(
        "SELECT b.rowid, b.text FROM block_text b
         JOIN threads t ON t.id = (b.rowid >> {SEQ_BITS})
         JOIN projects p ON p.id = t.project
         WHERE p.path = ?1 AND {filter}
         ORDER BY b.rowid"
    );
    let mut query = conn.prepare(&sql)?;
    let rows = query.query_map(params![project, arg], |r| {
        let row: i64 = r.get(0)?;
        Ok((row >> SEQ_BITS, (row & ((1 << SEQ_BITS) - 1)) as usize, r.get::<_, String>(1)?))
    })?;
    rows.collect()
}

/// The search key for a project, as `search` takes it.
pub fn search_key(project: &Project) -> String {
    project_key(project)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{agent::Event, model::Message};

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("chat-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn save(store: &mut Store, projects: &mut [Project], agents: &[AgentSpec]) {
        let plan = store.plan(projects, agents);
        write(&store.writer(), &plan).unwrap();
    }

    #[test]
    fn missions_survive_a_round_trip() {
        let dir = temp("missions");
        let store = Store::open_in(&dir).unwrap();
        let mut done = Mission::new(1, 9, 10);
        done.phase = missions::Phase::Recall { tries: 0 };
        let pin = done.pin.clone();
        done.submit(&pin, 20);
        let mut open = Mission::new(2, 3, 30);
        open.phase = missions::Phase::Recall { tries: 1 };
        write_mission(&store.writer(), &done).unwrap();
        write_mission(&store.writer(), &open).unwrap();
        // Writing again replaces it.
        write_mission(&store.writer(), &open).unwrap();
        let again = Store::open_in(&dir).unwrap();
        assert_eq!(again.load_missions(), vec![open, done]);
    }

    #[test]
    fn links_and_queued_messages_survive_a_save_and_load() {
        use crate::model::Sender;
        let dir = temp("links");
        let agents = AgentSpec::defaults();
        let mut store = Store::open_in(&dir).unwrap();
        let mut project = Project::chats();
        let mut thread = Thread::new(1, 0);
        thread.title = "Child".into();
        thread.blocks.push(Block::User(Message::now("review it")));
        thread.state = ThreadState::Done;
        thread.parent = Some(1);
        thread.root = Some(1);
        thread.hidden = true;
        thread.last_mode = Some("plan".into());
        // Queued behind a turn that hasn't ended: kept with its sender.
        thread.state = ThreadState::Running;
        thread.submit_from(Sender::Thread { id: 1, title: "Parent".into() }, "and this", "and this".into(), false);
        thread.state = ThreadState::Done;
        project.threads.push(thread);
        let mut projects = [project];
        save(&mut store, &mut projects, &agents);

        let store = Store::open_in(&dir).unwrap();
        let mut next = 0;
        let threads = store.load(&projects[0], &agents, 0, &mut next);
        let t = &threads[0];
        assert_eq!((t.parent, t.root, t.hidden, t.last_mode.as_deref()), (Some(1), Some(1), true, Some("plan")));
        assert_eq!(t.queued.len(), 1);
        assert_eq!(t.queued[0].from, Sender::Thread { id: 1, title: "Parent".into() });
        assert_eq!(t.queued[0].shown.as_ref(), "and this");
    }

    #[test]
    fn chatgpt_history_survives_a_restart_and_goes_with_its_thread() {
        use crate::chatgpt::{Item, Saved};
        let dir = temp("chatgpt-history");
        let agents = AgentSpec::defaults();
        let mut store = Store::open_in(&dir).unwrap();
        let chatgpt = agents.iter().position(AgentSpec::is_chatgpt).unwrap();
        let mut project = Project::chats();
        for (id, session) in [(1, "chatgpt-one"), (2, "chatgpt-two")] {
            let mut thread = Thread::new(id, chatgpt);
            thread.blocks.push(Block::User(Message::now("remember marigold")));
            thread.session_id = Some(session.into());
            project.threads.push(thread);
        }
        let mut projects = [project];
        save(&mut store, &mut projects, &agents);

        let history = store.chatgpt_history();
        assert_eq!(history.load("chatgpt-one").unwrap(), Saved::default());
        let turn = [Item::user("Remember the word marigold"), Item::assistant("Noted.")];
        history.append("chatgpt-one", "account-a", 0, &turn).unwrap();
        history.append("chatgpt-one", "account-a", 2, &[Item::user("What word?")]).unwrap();
        // Written twice, a turn is kept once.
        history.append("chatgpt-one", "account-a", 2, &[Item::user("What word?"), Item::assistant("Marigold.")]).unwrap();
        history.append("chatgpt-two", "account-b", 0, &[Item::user("Another thread")]).unwrap();
        // One no thread goes by, as after a thread was handed to another agent.
        history.append("chatgpt-orphan", "account-a", 0, &[Item::user("Left behind")]).unwrap();
        let whole = Saved {
            profile: Some("account-a".into()),
            items: vec![turn[0].clone(), turn[1].clone(), Item::user("What word?"), Item::assistant("Marigold.")],
        };
        assert_eq!(history.load("chatgpt-one").unwrap(), whole);

        // After a restart it is all there, in order, under the account it was sent with.
        let mut store = Store::open_in(&dir).unwrap();
        let history = store.chatgpt_history();
        assert_eq!(history.load("chatgpt-one").unwrap(), whole);
        assert_eq!(history.load("chatgpt-two").unwrap().profile.as_deref(), Some("account-b"));
        assert_eq!(history.load("chatgpt-orphan").unwrap(), Saved::default(), "history no thread goes by is cleared at launch");
        // The account a thread moved to is recorded with its next turn.
        history.append("chatgpt-two", "account-a", 1, &[Item::assistant("Hello.")]).unwrap();
        assert_eq!(history.load("chatgpt-two").unwrap().profile.as_deref(), Some("account-a"));
        // What a run with tools keeps reads back as it was written, beside the plain messages: the
        // model's own items, a call's result, and the note that a change was begun.
        let call = serde_json::json!({"type": "function_call", "call_id": "c1", "namespace": "workspace", "name": "edit_file", "arguments": "{}"});
        let worked = [Item::Output(call), Item::Intent { call_id: "c1".into() }, Item::result("c1", "{\"status\":\"ok\"}")];
        history.append("chatgpt-two", "account-a", 2, &worked).unwrap();
        let kept = history.load("chatgpt-two").unwrap().items;
        assert_eq!((kept.len(), &kept[2..]), (5, &worked[..]));
        assert_eq!(kept[2].call().map(|call| call.name).as_deref(), Some("edit_file"));

        // Deleting a thread deletes what it sent; the other thread's stays.
        let mut next = 0;
        let mut project = Project::chats();
        project.threads = store.load(&project, &agents, 0, &mut next);
        project.threads.retain(|t| t.session_id.as_deref() != Some("chatgpt-one"));
        let mut projects = [project];
        save(&mut store, &mut projects, &agents);
        assert_eq!(history.load("chatgpt-one").unwrap(), Saved::default());
        assert_eq!(history.load("chatgpt-two").unwrap().items.len(), 5, "the other thread keeps its messages and what its tools did");
        // And that thread's own going takes its calls and results with it.
        projects[0].threads.clear();
        save(&mut store, &mut projects, &agents);
        assert_eq!(history.load("chatgpt-two").unwrap(), Saved::default());
        // No token ever reaches this database: it has nowhere to put one.
        let columns: Vec<String> = {
            let conn = store.writer();
            let conn = conn.lock().unwrap();
            let mut q = conn.prepare("SELECT name FROM pragma_table_info('chatgpt_sessions') UNION ALL SELECT name FROM pragma_table_info('chatgpt_items')").unwrap();
            q.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
        };
        assert_eq!(columns, ["session", "profile", "session", "seq", "body"]);
    }

    #[test]
    fn threads_saved_before_the_provider_was_renamed_stay_with_it() {
        let dir = temp("renamed-agent");
        // As an earlier build had it: the native provider called ChatGPT, and an ACP agent beside it.
        let before = vec![AgentSpec::defaults().remove(0), AgentSpec::chatgpt("ChatGPT")];
        let mut store = Store::open_in(&dir).unwrap();
        let mut project = Project::chats();
        for (id, agent, session, title) in [(1, 1, Some("chatgpt-abc"), "Signed-in work"), (2, 1, None, "Never sent"), (3, 0, Some("claude-1"), "Claude's")] {
            let mut thread = Thread::new(id, agent);
            thread.title = title.into();
            thread.blocks.push(Block::User(Message::now("hi")));
            thread.session_id = session.map(str::to_string);
            thread.picks = vec![("mode".into(), "code".into()), ("model".into(), "gpt-x".into())];
            thread.state = ThreadState::Done;
            thread.stored = Some(store.reserve_id());
            project.threads.push(thread);
        }
        let mut projects = [project];
        write(&store.writer(), &store.plan(&mut projects, &before)).unwrap();

        // The next launch: the same agents in the same places, the provider now called OpenAI.
        let after = vec![before[0].clone(), AgentSpec::chatgpt("OpenAI")];
        let loaded = |store: &Store| {
            let mut next = 10;
            let mut threads = store.load(&projects[0], &after, 0, &mut next);
            threads.sort_by_key(|t| t.stored);
            threads.iter().map(|t| (t.title.to_string(), t.agent)).collect::<Vec<_>>()
        };
        let store = Store::open_in(&dir).unwrap();
        let expected = [("Signed-in work".to_string(), 1), ("Never sent".to_string(), 1), ("Claude's".to_string(), 0)];
        // Even before anything is rewritten, a thread is found by what it is, not handed to the default agent.
        assert_eq!(loaded(&store), expected);
        let names = |store: &Store| -> Vec<String> {
            let conn = store.writer();
            let conn = conn.lock().unwrap();
            let mut q = conn.prepare("SELECT agent FROM threads ORDER BY id").unwrap();
            q.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
        };
        assert_eq!(names(&store), ["ChatGPT", "ChatGPT", "Claude Code"]);
        store.rename_agents(&[("ChatGPT".into(), "OpenAI".into())], &after);
        assert_eq!(names(&store), ["OpenAI", "OpenAI", "Claude Code"]);
        assert_eq!(loaded(&store), expected);
        // What a thread picked is kept as it was: its session reads the old mode's name when it opens.
        let mut next = 20;
        let kept = store.load(&projects[0], &after, 0, &mut next);
        assert!(kept.iter().all(|t| t.picks.contains(&("model".to_string(), "gpt-x".to_string()))));
        // A name an agent still goes by is that agent's: its threads aren't moved.
        store.rename_agents(&[("Claude Code".into(), "OpenAI".into())], &after);
        assert_eq!(names(&store), ["OpenAI", "OpenAI", "Claude Code"]);
        // An ACP agent merely called ChatGPT keeps the threads saved under that name.
        let named = vec![AgentSpec { name: "ChatGPT".into(), command: "my-agent".into(), args: Vec::new(), backend: Default::default() }, AgentSpec::chatgpt("OpenAI")];
        assert_eq!(agent_of(&named, "ChatGPT", Some("acp-session")), Some(0));
        assert_eq!(agent_of(&named, "ChatGPT (your plan)", None), Some(1));
        assert_eq!(agent_of(&named, "Gone", Some("chatgpt-xyz")), Some(1));
        assert_eq!(agent_of(&named, "Gone", Some("other")), None);
    }

    #[test]
    fn tasks_survive_a_save_and_load() {
        use crate::task::{Delivery, Task, TaskStatus};
        use crate::thread_tool::Role;
        let dir = temp("tasks");
        let agents = AgentSpec::defaults();
        let mut store = Store::open_in(&dir).unwrap();
        let mut project = Project::chats();
        for (id, title) in [(1, "Parent"), (2, "Child")] {
            let mut t = Thread::new(id, 0);
            t.title = title.into();
            t.blocks.push(Block::User(Message::now("hi")));
            t.state = ThreadState::Done;
            t.stored = Some(store.reserve_id());
            project.threads.push(t);
        }
        let (parent, child) = (project.threads[0].stored.unwrap(), project.threads[1].stored.unwrap());
        let mut projects = [project];
        let task = Task { id: 7, parent, child, prompt: "review it".into(), role: Role::Review, status: TaskStatus::Completed, result: Some("looks fine".into()), delivery: Delivery::Owed, created_at: 1, ended_at: Some(2) };
        // One for a thread that isn't saved is left out, not an error.
        let stray = Task { id: 8, child: 999, ..task.clone() };
        let mut plan = store.plan(&mut projects, &agents);
        plan.tasks = vec![task.clone(), stray];
        write(&store.writer(), &plan).unwrap();
        let mut done = task.clone();
        done.delivery = Delivery::Delivered;
        let mut plan = store.plan(&mut projects, &agents);
        plan.tasks = vec![done.clone()];
        write(&store.writer(), &plan).unwrap();

        let store = Store::open_in(&dir).unwrap();
        assert_eq!(store.load_tasks(), vec![done]);
    }

    #[test]
    fn threads_survive_a_round_trip_and_load_when_opened() {
        let dir = temp("round-trip");
        let agents = AgentSpec::defaults();
        let mut store = Store::open_in(&dir).unwrap();
        let mut project = Project::chats();
        let mut thread = Thread::new(1, 1);
        thread.title = "Add a greeting".into();
        thread.blocks.push(Block::User(Message::now("add a greeting")));
        thread.apply(Event::Text("Done.".into()));
        thread.session_id = Some("s-1".into());
        thread.picks = vec![("model".into(), "small".into())];
        thread.mark_active(1_000);
        project.threads.push(thread);
        project.threads.push(Thread::new(2, 0));
        let mut projects = [project];
        save(&mut store, &mut projects, &agents);

        let store = Store::open_in(&dir).unwrap();
        let mut next = 0;
        let mut threads = store.load(&projects[0], &agents, 0, &mut next);
        assert_eq!(threads.len(), 1, "empty threads aren't saved");
        let t = &mut threads[0];
        assert!(t.unloaded && t.blocks.is_empty(), "blocks wait until it's opened");
        assert!(!t.is_blank(), "and it isn't taken for a new thread meanwhile");
        assert_eq!((t.title.as_ref(), t.agent, t.created_at), ("Add a greeting", 1, Some(1_000)));
        assert_eq!(t.session_id.as_deref(), Some("s-1"));
        assert_eq!(t.picks, [("model".to_string(), "small".to_string())]);
        store.load_blocks(t);
        assert!(!t.unloaded);
        assert!(matches!(&t.blocks[0], Block::User(m) if m.at.is_some()), "a message keeps its time");
        assert!(matches!(&t.blocks[1], Block::Text(x) if x == "Done."));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_turn_cut_off_by_quitting_comes_back_stopped() {
        let dir = temp("cut-off");
        let agents = AgentSpec::defaults();
        let mut store = Store::open_in(&dir).unwrap();
        let mut thread = Thread::new(1, 0);
        thread.blocks.push(Block::User(Message::now("go")));
        thread.state = ThreadState::Running;
        thread.turn_began = Some(crate::model::now_ms() - 5_000);
        let mut project = Project::chats();
        project.threads.push(thread);
        let mut projects = [project];
        save(&mut store, &mut projects, &agents);

        let mut next = 0;
        let threads = Store::open_in(&dir).unwrap().load(&projects[0], &agents, 0, &mut next);
        let t = &threads[0];
        assert!(t.state == ThreadState::Idle && !t.unloaded, "read whole to be put to rest");
        assert!(
            matches!(t.blocks.last(), Some(Block::TurnEnded { worked_ms, .. }) if (5_000..60_000).contains(worked_ms)),
            "a cut-off turn says how long it ran, up to the last save"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn saves_write_only_what_changed() {
        let dir = temp("changes");
        let agents = AgentSpec::defaults();
        let mut store = Store::open_in(&dir).unwrap();
        let mut thread = Thread::new(1, 0);
        thread.blocks.push(Block::User(Message::now("one")));
        thread.blocks.push(Block::Text("two".into()));
        let mut project = Project::chats();
        project.threads.push(thread);
        let mut projects = [project];
        let writes = |plan: &Plan| plan.projects[0].threads[0].blocks.as_ref().map(|b| b.writes.iter().map(|w| w.seq).collect::<Vec<_>>());
        let plan = store.plan(&mut projects, &agents);
        assert_eq!(writes(&plan), Some(vec![0, 1]));
        write(&store.writer(), &plan).unwrap();
        // A chunk streams into the last block.
        projects[0].threads[0].apply(Event::Text(" and more".into()));
        let plan = store.plan(&mut projects, &agents);
        assert_eq!(writes(&plan), Some(vec![1]), "only the block that grew");
        write(&store.writer(), &plan).unwrap();
        assert_eq!(writes(&store.plan(&mut projects, &agents)), Some(vec![]), "nothing new, nothing written");

        let mut next = 0;
        let mut threads = store.load(&projects[0], &agents, 0, &mut next);
        store.load_blocks(&mut threads[0]);
        assert!(matches!(&threads[0].blocks[1], Block::Text(t) if t == "two and more"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn searches_what_was_said() {
        let dir = temp("search");
        let agents = AgentSpec::defaults();
        let mut store = Store::open_in(&dir).unwrap();
        let mut a = Thread::new(1, 0);
        a.blocks.push(Block::User(Message::now("Where is the Lighthouse?")));
        a.blocks.push(Block::Thought("lighthouse, privately".into()));
        a.blocks.push(Block::Text("Past the lighthouse.".into()));
        let mut b = Thread::new(2, 0);
        b.blocks.push(Block::Text("nothing here".into()));
        let mut project = Project::chats();
        project.threads.extend([a, b]);
        let mut projects = [project];
        save(&mut store, &mut projects, &agents);
        let id = projects[0].threads[0].stored.unwrap();
        let db = store.path().to_path_buf();
        let found = |q: &str| search(&db, "", q).unwrap().into_iter().map(|(t, seq, _)| (t, seq)).collect::<Vec<_>>();
        assert_eq!(found("LIGHTHOUSE"), [(id, 0), (id, 2)], "ignoring case, leaving out thoughts");
        assert_eq!(found("ou"), [(id, 0), (id, 2)], "shorter than a trigram still finds");
        assert!(found("\"quoted\" 100%_").is_empty());
        assert!(search(store.path(), "/elsewhere", "lighthouse").unwrap().is_empty(), "only the project's threads");

        // A thread gone from the list goes from the index too.
        projects[0].threads.remove(0);
        save(&mut store, &mut projects, &agents);
        assert!(found("lighthouse").is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn finished_turns_and_limit_changes_are_kept_for_the_dashboard() {
        use crate::agent::{LimitStatus, RateLimit, Tokens};
        let dir = temp("turns");
        let agents = AgentSpec::defaults();
        let mut store = Store::open_in(&dir).unwrap();
        let mut thread = Thread::new(1, 0);
        thread.title = "Count tokens".into();
        thread.blocks.push(Block::User(Message::now("go")));
        let tokens = Tokens { input: 10, output: 20, cache_read: 300, cache_write: 40 };
        thread.finished.push(crate::model::TurnRecord {
            started_at: 1_000,
            ended_at: 61_000,
            tokens,
            models: vec![("claude-opus-5-5".into(), tokens)],
            cost: 0.5,
            currency: Some("USD".into()),
            tools: vec![("Edit".into(), 3, 1)],
            adds: 12,
            dels: 4,
            files: 2,
            allowed: 2,
            denied: 1,
            stop: "finished",
            rebuilt: false,
        });
        let mut project = Project::chats();
        project.threads.push(thread);
        let mut projects = [project];
        let limit = |used| RateLimit { window: "seven_day".into(), status: LimitStatus::Allowed, used: Some(used), resets_at: Some(9) };
        store.note_limits("Claude", &[limit(40.)]);
        store.note_limits("Claude", &[limit(40.)]);
        store.note_limits("Claude", &[limit(41.)]);
        save(&mut store, &mut projects, &agents);
        assert!(projects[0].threads[0].finished.is_empty(), "written once");
        save(&mut store, &mut projects, &agents);

        let h = history(store.path()).unwrap();
        assert_eq!(h.turns.len(), 1);
        let t = &h.turns[0];
        assert_eq!((t.thread, t.project.as_str(), t.tokens, t.cost), (projects[0].threads[0].stored, "", tokens, 0.5));
        let reopened = store.load(&projects[0], &agents, 0, &mut 0);
        assert_eq!(reopened[0].reported_tokens(), tokens);
        assert_eq!(t.models, vec![("claude-opus-5-5".to_string(), tokens)]);
        assert_eq!(t.tools, vec![("Edit".to_string(), 3, 1)]);
        assert_eq!((t.adds, t.dels, t.files, t.allowed, t.denied), (12, 4, 2, 2, 1));
        assert_eq!(h.limits.iter().map(|l| l.used).collect::<Vec<_>>(), [Some(40.), Some(41.)], "only changes");
        assert_eq!(h.titles.get(&t.thread.unwrap()).map(String::as_str), Some("Count tokens"));

        // A deleted thread's id isn't handed out again: its turns would follow.
        projects[0].threads.clear();
        save(&mut store, &mut projects, &agents);
        let store = Store::open_in(&dir).unwrap();
        assert!(store.next_id > t.thread.unwrap());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn turns_are_rebuilt_from_threads_saved_before_they_were_counted() {
        use crate::agent::{Answer, FileDiff, Kind, Status};
        use crate::model::{Permission, ToolCall};
        let dir = temp("backfill");
        std::fs::create_dir_all(&dir).unwrap();
        // A database from before the backfill: every migration up to it.
        let before: Vec<_> = migrations::MIGRATIONS.iter().copied().filter(|(n, _)| !n.ends_with("_backfill_turns")).collect();
        let mut conn = connect(&dir.join("chat.db")).unwrap();
        migrations::run(&mut conn, &before, |_, _| Ok(())).unwrap();
        let tool = |id: &str, kind, diffs| {
            Block::Tool(ToolCall { id: id.into(), title: String::new(), kind, status: Status::Done, diffs, output: String::new(), locations: Vec::new(), subagent: None })
        };
        let answers = vec![Answer { id: "y".into(), name: "Allow".into(), allow: true }, Answer { id: "n".into(), name: "Reject".into(), allow: false }];
        let blocks = vec![
            Block::User(Message { text: "one".into(), at: Some(1_000), from: Default::default() }),
            tool("r", Kind::Read, Vec::new()),
            tool("e", Kind::Edit, vec![FileDiff { path: "a.rs".into(), old: Some("a\n".into()), new: "a\nb\nc\n".into() }]),
            Block::Permission(Permission { id: 1, title: "Edit".into(), answers: answers.clone(), chosen: Some("Allow".into()), tool: String::new() }),
            Block::TurnEnded { at: 31_000, worked_ms: 30_000 },
            Block::User(Message { text: "two".into(), at: Some(100_000), from: Default::default() }),
            Block::Permission(Permission { id: 2, title: "Run".into(), answers, chosen: Some("Reject".into()), tool: String::new() }),
            Block::TurnEnded { at: 190_000, worked_ms: 90_000 },
            // Counted live already: left be.
            Block::User(Message { text: "three".into(), at: Some(500_000), from: Default::default() }),
            Block::TurnEnded { at: 560_000, worked_ms: 60_000 },
        ];
        {
            let tx = conn.transaction().unwrap();
            tx.execute("INSERT INTO projects (path) VALUES ('/p')", []).unwrap();
            tx.execute(
                "INSERT INTO threads (id, project, position, title, agent, state, unread, picks, worktrees, plan, cost, saved_at)
                 VALUES (7, 1, 0, 'Old', 'Claude', '\"Done\"', 0, '[]', '{}', '[]', '[3.0,\"USD\"]', 0)",
                [],
            )
            .unwrap();
            for (seq, b) in blocks.iter().enumerate() {
                tx.execute("INSERT INTO blocks (thread, seq, body) VALUES (7, ?1, ?2)", params![seq as i64, json(b)]).unwrap();
            }
            tx.execute(
                "INSERT INTO turns (thread, project, agent, started_at, ended_at, input, output, cache_read, cache_write, cost, adds, dels, files, allowed, denied, stop)
                 VALUES (7, '/p', 'Claude', 500000, 560000, 5, 5, 0, 0, 1.0, 0, 0, 0, 0, 0, 'finished')",
                [],
            )
            .unwrap();
            tx.commit().unwrap();
        }
        drop(conn);

        let store = Store::open_in(&dir).unwrap();
        let h = history(store.path()).unwrap();
        assert_eq!(h.turns.len(), 3, "two rebuilt, beside the one counted live");
        let (a, b) = (&h.turns[0], &h.turns[1]);
        assert!(a.rebuilt && b.rebuilt && !h.turns[2].rebuilt);
        assert_eq!((a.started_at, a.ended_at, b.started_at), (1_000, 31_000, 100_000));
        assert_eq!(a.tools, vec![("Edit".to_string(), 1, 0), ("Read".to_string(), 1, 0)]);
        assert_eq!((a.adds, a.dels, a.files, a.allowed), (2, 0, 1, 1));
        assert_eq!((b.denied, b.tools.len()), (1, 0), "a denial that can't say its tool counts only as a denial");
        // The $2 not counted live, shared 30s to 90s.
        assert!((a.cost - 0.5).abs() < 1e-9 && (b.cost - 1.5).abs() < 1e-9, "{} {}", a.cost, b.cost);
        assert_eq!(a.currency.as_deref(), Some("USD"));
        assert_eq!(a.tokens.total(), 0);
        drop(store);
        let again = Store::open_in(&dir).unwrap();
        assert_eq!(history(again.path()).unwrap().turns.len(), 3, "rebuilt once");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn old_thread_files_are_read_in_once() {
        let dir = temp("import");
        let agents = AgentSpec::defaults();
        std::fs::create_dir_all(dir.join("threads")).unwrap();
        let old = serde_json::json!({
            "path": null, "saved_at": 50_000,
            "threads": [{
                "title": "Old", "agent": "Codex", "state": "Idle", "created_at": 1_000, "active_at": 7_000,
                "blocks": [
                    {"User": {"text": "hi there", "at": 1_000}},
                    {"TurnEnded": {"at": 7_000, "worked_ms": 6_000}},
                ],
            }],
        });
        std::fs::write(dir.join("threads/chats.json"), serde_json::to_vec(&old).unwrap()).unwrap();
        std::fs::write(dir.join("threads/broken.json"), b"{ not json").unwrap();

        let store = Store::open_in(&dir).unwrap();
        let mut next = 0;
        let mut threads = store.load(&Project::chats(), &agents, 0, &mut next);
        assert_eq!(threads.len(), 1);
        assert_eq!((threads[0].title.as_ref(), threads[0].agent, threads[0].active_at), ("Old", 1, Some(7_000)));
        store.load_blocks(&mut threads[0]);
        assert_eq!(threads[0].blocks.len(), 2);
        assert_eq!(search(store.path(), "", "there").unwrap().len(), 1, "imported text is searchable");
        assert!(dir.join("threads/chats.json.old").exists() && !dir.join("threads/chats.json").exists());
        assert!(dir.join("threads/broken.json").exists(), "a file that can't be read is left alone");
        drop(store);

        // Opening again doesn't read anything in twice.
        let store = Store::open_in(&dir).unwrap();
        assert_eq!(store.load(&Project::chats(), &agents, 0, &mut next).len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}
