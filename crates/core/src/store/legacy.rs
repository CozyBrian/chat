//! What's left of how threads were kept before the database: the one-off
//! import of the old thread files, and rebuilding turns for threads saved
//! before turns were counted. Both run once, from migrations.
//!
//! Before the database, each project's threads were one JSON file under
//! `threads/`. They're read in once, when the database is made.
use super::{BlockChanges, BlockWrite, ThreadPlan, json, parse, said, write_thread, write_turn};
use crate::{
    agent::Step,
    model::{Block, ThreadState, TurnRecord},
};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
struct SavedProject {
    path: Option<PathBuf>,
    #[serde(default)]
    saved_at: Option<i64>,
    threads: Vec<SavedThread>,
}

#[derive(Deserialize)]
struct SavedThread {
    title: String,
    agent: String,
    state: ThreadState,
    #[serde(default)]
    unread: bool,
    #[serde(default)]
    session: Option<String>,
    #[serde(default)]
    picks: Vec<(String, String)>,
    #[serde(default)]
    worktrees: std::collections::BTreeMap<PathBuf, PathBuf>,
    blocks: Vec<Block>,
    #[serde(default)]
    plan: Vec<(Step, String)>,
    #[serde(default)]
    usage: Option<(u64, u64)>,
    #[serde(default)]
    cost: Option<(f64, String)>,
    #[serde(default)]
    turn_began: Option<i64>,
    #[serde(default)]
    created_at: Option<i64>,
    #[serde(default)]
    active_at: Option<i64>,
}

/// Read every old thread file in `dir` into the database. Says which files
/// went in; one that can't be read is left where it is.
pub(super) fn import_json(tx: &rusqlite::Transaction, dir: &Path) -> rusqlite::Result<Vec<PathBuf>> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Ok(Vec::new()) };
    let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json")).collect();
    files.sort();
    let mut imported = Vec::new();
    let mut next_id: i64 = 1;
    for file in files {
        let Some(saved) = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice::<SavedProject>(&b).ok()) else {
            eprintln!("chat: left {} as it is: it couldn't be read", file.display());
            continue;
        };
        let key = saved.path.as_deref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        tx.execute("INSERT INTO projects (path) VALUES (?1) ON CONFLICT(path) DO NOTHING", [&key])?;
        let project: i64 = tx.query_row("SELECT id FROM projects WHERE path = ?1", [&key], |r| r.get(0))?;
        let saved_at = saved.saved_at.unwrap_or(0);
        for (position, s) in saved.threads.into_iter().enumerate() {
            let id = next_id;
            next_id += 1;
            let writes = s
                .blocks
                .iter()
                .enumerate()
                .map(|(seq, b)| BlockWrite { seq: seq as i64, body: json(b), text: said(b).map(str::to_string) })
                .collect();
            let plan = ThreadPlan {
                id,
                position: position as i64,
                title: s.title,
                agent: s.agent,
                state: json(&s.state),
                unread: s.unread,
                session: s.session,
                picks: json(&s.picks),
                worktrees: json(&s.worktrees),
                plan: json(&s.plan),
                usage: s.usage.map(|u| json(&u)),
                cost: s.cost.as_ref().map(json),
                turn_began: s.turn_began,
                created_at: s.created_at,
                active_at: s.active_at,
                links: None,
                blocks: Some(BlockChanges { len: s.blocks.len() as i64, writes }),
                turns: Vec::new(),
            };
            write_thread(tx, project, &plan, saved_at)?;
        }
        imported.push(file);
    }
    Ok(imported)
}

/// Rebuild the turns of threads saved before turns were counted, from their
/// blocks: a turn runs from a message sent to its `TurnEnded`, which says when
/// it ended and how long the agent worked. Tokens weren't kept, so there are
/// none; the thread's cost, less what turns already counted, is shared out by
/// time worked. Turns from when a thread's live counting began are left be.
pub(super) fn backfill_turns(tx: &rusqlite::Transaction) -> rusqlite::Result<()> {
    let live: std::collections::HashMap<i64, (i64, f64)> = {
        let mut q = tx.prepare("SELECT thread, min(started_at), sum(cost) FROM turns WHERE thread IS NOT NULL GROUP BY thread")?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let threads: Vec<(i64, String, String, Option<String>)> = {
        let mut q = tx.prepare("SELECT t.id, p.path, t.agent, t.cost FROM threads t JOIN projects p ON p.id = t.project")?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for (id, project, agent, cost) in threads {
        let blocks: Vec<Block> = {
            let mut q = tx.prepare_cached("SELECT body FROM blocks WHERE thread = ?1 ORDER BY seq")?;
            let rows = q.query_map([id], |r| r.get::<_, String>(0))?;
            rows.filter_map(|b| b.ok().and_then(|b| serde_json::from_str(&b).ok())).collect()
        };
        let (live_from, live_cost) = live.get(&id).copied().map_or((i64::MAX, 0.), |(from, cost)| (from, cost));
        let mut turns = Vec::new();
        let mut start = 0;
        for (i, block) in blocks.iter().enumerate() {
            let Block::TurnEnded { at, worked_ms } = block else { continue };
            let turn = &blocks[start..i];
            start = i + 1;
            let sent = turn.iter().find_map(|b| match b {
                Block::User(m) => Some(m.at),
                _ => None,
            });
            // Only a turn something was sent for, and one not counted live.
            let Some(sent) = sent else { continue };
            if *at >= live_from {
                continue;
            }
            let began = if *worked_ms > 0 { at - *worked_ms as i64 } else { sent.unwrap_or(*at) };
            let mut record = TurnRecord { started_at: began, ended_at: *at, stop: "finished", rebuilt: true, ..Default::default() };
            crate::model::tally(turn, &mut record);
            turns.push(record);
        }
        if turns.is_empty() {
            continue;
        }
        let (amount, currency) = parse::<(f64, String)>(cost).map_or((0., None), |(a, c)| (a, Some(c)));
        let left = (amount - live_cost).max(0.);
        let worked: i64 = turns.iter().map(|t| t.ended_at - t.started_at).sum();
        let n = turns.len() as f64;
        for t in &mut turns {
            t.cost = if worked > 0 { left * (t.ended_at - t.started_at) as f64 / worked as f64 } else { left / n };
            t.currency = currency.clone();
            write_turn(tx, id, &project, &agent, t)?;
        }
    }
    Ok(())
}
