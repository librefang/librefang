//! Durable per-conversation turn queue.
//!
//! A message that arrives while the agent is already working on a session must
//! not be dropped, must not start a second concurrent turn on the same
//! conversation, and must not be lost if the app or the daemon restarts. The
//! queue is per lane (`agent_id`, `session_id`) and lives in SQLite for exactly
//! that reason: every surface attached to the same conversation sees the same
//! list, and a restart only converts in-flight rows to `lost` (reported to the
//! operator for an explicit discard) instead of silently forgetting them.
//!
//! Pause is a property of the lane, not of a row: pausing the queue must not
//! mark each entry, and a lane that is resumed keeps its order.
//!
//! Scope of v1: the body is stored verbatim with the sender and channel it came
//! from; attachments are out of scope (they go through the media store first
//! and the queue only carries ids, which is a later schema change). Retention:
//! completed turns are deleted on `complete`, so the table only ever holds work
//! that has not been answered yet.

use librefang_types::error::{LibreFangError, LibreFangResult};
use r2d2::Pool;
use r2d2_sqlite::SqliteConnectionManager;
use rusqlite::OptionalExtension;

/// State of one queued turn.
///
/// `InFlight` means a worker claimed it; if the process dies while a row is in
/// this state, boot rewrites it to [`QueueState::Lost`] — the turn cannot be
/// finished or safely repeated, so the operator decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueState {
    Pending,
    InFlight,
    Lost,
}

impl QueueState {
    fn as_str(self) -> &'static str {
        match self {
            QueueState::Pending => "pending",
            QueueState::InFlight => "in_flight",
            QueueState::Lost => "lost",
        }
    }

    fn parse(raw: &str) -> LibreFangResult<Self> {
        match raw {
            "pending" => Ok(QueueState::Pending),
            "in_flight" => Ok(QueueState::InFlight),
            "lost" => Ok(QueueState::Lost),
            other => Err(LibreFangError::memory_msg(format!(
                "unknown turn queue state {other:?}"
            ))),
        }
    }
}

/// One queued turn as the operator sees it.
#[derive(Debug, Clone)]
pub struct TurnQueueEntry {
    pub id: i64,
    /// Stable id the surfaces use to edit, discard or reference the entry.
    pub admission_id: String,
    pub agent_id: String,
    pub session_id: String,
    pub sender_id: String,
    pub channel: String,
    pub body: String,
    pub state: QueueState,
    pub created_at: String,
}

/// Durable per-lane turn queue backed by SQLite.
///
/// Shares the connection pool every other store in `MemorySubstrate` uses. The
/// `turn_queue` and `turn_queue_pauses` tables are created by
/// `migration::migrate_v68`.
#[derive(Clone)]
pub struct TurnQueueStore {
    pool: Pool<SqliteConnectionManager>,
}

impl TurnQueueStore {
    /// Wrap an existing connection pool.
    ///
    /// The caller must ensure `migration::run_migrations` has already executed
    /// so the queue tables exist.
    pub fn new(pool: Pool<SqliteConnectionManager>) -> Self {
        Self { pool }
    }

    /// Append one turn to its lane and return it.
    ///
    /// The row is always `Pending` on arrival, even when the lane is paused: a
    /// paused queue still accepts work (the pause is the operator's "do not
    /// start these yet"), and dropping the message instead would be the data
    /// loss this store exists to prevent.
    pub fn enqueue(
        &self,
        agent_id: &str,
        session_id: &str,
        sender_id: &str,
        channel: &str,
        body: &str,
    ) -> LibreFangResult<TurnQueueEntry> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let admission_id = uuid::Uuid::new_v4().to_string();
        conn.execute(
            "INSERT INTO turn_queue (admission_id, agent_id, session_id, sender_id, channel, body)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![admission_id, agent_id, session_id, sender_id, channel, body],
        )
        .map_err(LibreFangError::memory)?;
        let id = conn.last_insert_rowid();
        // Release the pooled connection before re-reading: a single-connection
        // pool (tests, and any pool of size 1) would otherwise deadlock here
        // waiting for the connection this function is still holding.
        drop(conn);
        self.get(id)?.ok_or_else(|| {
            LibreFangError::memory_msg("turn queue row vanished right after insert".to_string())
        })
    }

    /// Read one entry by row id.
    pub fn get(&self, id: i64) -> LibreFangResult<Option<TurnQueueEntry>> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        conn.query_row(
            "SELECT id, admission_id, agent_id, session_id, sender_id, channel, body, state, created_at
             FROM turn_queue WHERE id = ?1",
            [id],
            row_from_sql,
        )
        .optional()
        .map_err(LibreFangError::memory)
    }

    /// Pending turns of one lane, oldest first — the order the operator queued.
    pub fn lane(&self, agent_id: &str, session_id: &str) -> LibreFangResult<Vec<TurnQueueEntry>> {
        self.list_state(agent_id, session_id, QueueState::Pending)
    }

    /// Turns of one lane in a given state, oldest first.
    pub fn list_state(
        &self,
        agent_id: &str,
        session_id: &str,
        state: QueueState,
    ) -> LibreFangResult<Vec<TurnQueueEntry>> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let mut stmt = conn
            .prepare(
                "SELECT id, admission_id, agent_id, session_id, sender_id, channel, body, state, created_at
                 FROM turn_queue
                 WHERE agent_id = ?1 AND session_id = ?2 AND state = ?3
                 ORDER BY id ASC",
            )
            .map_err(LibreFangError::memory)?;
        let rows = stmt
            .query_map(
                rusqlite::params![agent_id, session_id, state.as_str()],
                row_from_sql,
            )
            .map_err(LibreFangError::memory)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(LibreFangError::memory)?;
        Ok(rows)
    }

    /// Claim the head of the lane for a worker.
    ///
    /// Returns `None` when the lane is empty, paused, or already has a row in
    /// flight: one turn at a time per conversation, and the runner claims
    /// before the turn takes the kernel's lock. The read and the state
    /// change share one `Immediate` transaction so two workers cannot claim the
    /// same row.
    pub fn claim_next(
        &self,
        agent_id: &str,
        session_id: &str,
    ) -> LibreFangResult<Option<TurnQueueEntry>> {
        let mut conn = self.pool.get().map_err(LibreFangError::memory)?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(LibreFangError::memory)?;
        let paused: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM turn_queue_pauses WHERE agent_id = ?1 AND session_id = ?2",
                rusqlite::params![agent_id, session_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(LibreFangError::memory)?;
        if paused.is_some() {
            return Ok(None);
        }
        // One turn at a time per lane. The runner claims a row *before* the
        // turn takes the conversation lock, so without this check a second
        // runner could claim the next row in that window and then park on the
        // mutex, breaking FIFO order. A lane with a row already in flight
        // serves nobody else until that row completes or boot marks it lost.
        let in_flight: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM turn_queue
                 WHERE agent_id = ?1 AND session_id = ?2 AND state = 'in_flight'",
                rusqlite::params![agent_id, session_id],
                |row| row.get(0),
            )
            .map_err(LibreFangError::memory)?;
        if in_flight > 0 {
            return Ok(None);
        }
        let head: Option<i64> = tx
            .query_row(
                "SELECT id FROM turn_queue
                 WHERE agent_id = ?1 AND session_id = ?2 AND state = 'pending'
                 ORDER BY id ASC LIMIT 1",
                rusqlite::params![agent_id, session_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(LibreFangError::memory)?;
        let Some(id) = head else {
            return Ok(None);
        };
        tx.execute(
            "UPDATE turn_queue SET state = 'in_flight', claimed_at = datetime('now') WHERE id = ?1",
            [id],
        )
        .map_err(LibreFangError::memory)?;
        let entry: Option<TurnQueueEntry> = tx
            .query_row(
                "SELECT id, admission_id, agent_id, session_id, sender_id, channel, body, state, created_at
                 FROM turn_queue WHERE id = ?1",
                [id],
                row_from_sql,
            )
            .optional()
            .map_err(LibreFangError::memory)?;
        tx.commit().map_err(LibreFangError::memory)?;
        Ok(entry)
    }

    /// Remove a turn that has been answered.
    pub fn complete(&self, admission_id: &str) -> LibreFangResult<bool> {
        self.delete(admission_id)
    }

    /// Discard a pending or lost turn belonging to this agent.
    ///
    /// Check the state in the DELETE so a stale queue view cannot remove a runner's claim and let the next turn start early.
    /// Returns `false` for an in-flight turn, a missing admission, or another agent's turn.
    pub fn discard(&self, agent_id: &str, admission_id: &str) -> LibreFangResult<bool> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let changed = conn
            .execute(
                "DELETE FROM turn_queue
                 WHERE admission_id = ?1 AND agent_id = ?2 AND state IN ('pending', 'lost')",
                rusqlite::params![admission_id, agent_id],
            )
            .map_err(LibreFangError::memory)?;
        Ok(changed > 0)
    }

    /// Put a claimed turn back at its place in the lane.
    ///
    /// Used when the runner could not start the turn at all (the agent is not
    /// registered yet during boot, the driver refused): deleting it, as
    /// `complete` would, silently loses work that never ran.
    pub fn requeue(&self, agent_id: &str, admission_id: &str) -> LibreFangResult<bool> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let changed = conn
            .execute(
                "UPDATE turn_queue SET state = 'pending', claimed_at = NULL
                 WHERE admission_id = ?1 AND agent_id = ?2 AND state = 'in_flight'",
                rusqlite::params![admission_id, agent_id],
            )
            .map_err(LibreFangError::memory)?;
        Ok(changed > 0)
    }

    /// Demote one claimed turn to `lost` (it ran but its outcome is unknown).
    pub fn mark_lost(&self, agent_id: &str, admission_id: &str) -> LibreFangResult<bool> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let changed = conn
            .execute(
                "UPDATE turn_queue SET state = 'lost'
                 WHERE admission_id = ?1 AND agent_id = ?2 AND state = 'in_flight'",
                rusqlite::params![admission_id, agent_id],
            )
            .map_err(LibreFangError::memory)?;
        Ok(changed > 0)
    }

    /// Whether the lane still holds work ahead of a new message: a `pending` row, or one a runner has claimed but not finished.
    ///
    /// The gate queues behind such a lane even when no turn holds the conversation lock, because a runner claims its row before it takes that lock: a direct dispatch in that window would overtake the queued turns and break FIFO order.
    /// `lost` rows are excluded, since nothing will ever run them.
    pub fn has_pending_or_in_flight(
        &self,
        agent_id: &str,
        session_id: &str,
    ) -> LibreFangResult<bool> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let found: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM turn_queue
                 WHERE agent_id = ?1 AND session_id = ?2 AND state IN ('pending', 'in_flight')
                 LIMIT 1",
                rusqlite::params![agent_id, session_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(LibreFangError::memory)?;
        Ok(found.is_some())
    }

    /// Every lane that still has pending turns, for the boot sweep.
    pub fn lanes_with_pending(&self) -> LibreFangResult<Vec<(String, String)>> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let mut stmt = conn
            .prepare("SELECT DISTINCT agent_id, session_id FROM turn_queue WHERE state = 'pending'")
            .map_err(LibreFangError::memory)?;
        let rows = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(LibreFangError::memory)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(LibreFangError::memory)?;
        Ok(rows)
    }

    fn delete(&self, admission_id: &str) -> LibreFangResult<bool> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let changed = conn
            .execute(
                "DELETE FROM turn_queue WHERE admission_id = ?1",
                [admission_id],
            )
            .map_err(LibreFangError::memory)?;
        Ok(changed > 0)
    }

    /// Rewrite every in-flight row to `lost`; called once at boot.
    ///
    /// A turn interrupted mid-flight cannot be finished or repeated safely, so
    /// it is not silently retried: it stays visible as `lost` until the
    /// operator discards it, and the turns queued behind it keep their order.
    /// Returns how many rows were rewritten.
    pub fn mark_lost_in_flight(&self) -> LibreFangResult<usize> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        conn.execute(
            "UPDATE turn_queue SET state = 'lost' WHERE state = 'in_flight'",
            [],
        )
        .map_err(LibreFangError::memory)
    }

    /// Pause a lane: new work is accepted but nothing is claimed.
    pub fn pause(&self, agent_id: &str, session_id: &str) -> LibreFangResult<()> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        conn.execute(
            "INSERT OR IGNORE INTO turn_queue_pauses (agent_id, session_id) VALUES (?1, ?2)",
            rusqlite::params![agent_id, session_id],
        )
        .map_err(LibreFangError::memory)?;
        Ok(())
    }

    /// Resume a paused lane; queued turns stay in order.
    pub fn resume(&self, agent_id: &str, session_id: &str) -> LibreFangResult<()> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        conn.execute(
            "DELETE FROM turn_queue_pauses WHERE agent_id = ?1 AND session_id = ?2",
            rusqlite::params![agent_id, session_id],
        )
        .map_err(LibreFangError::memory)?;
        Ok(())
    }

    /// Whether the lane is paused.
    pub fn is_paused(&self, agent_id: &str, session_id: &str) -> LibreFangResult<bool> {
        let conn = self.pool.get().map_err(LibreFangError::memory)?;
        let paused: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM turn_queue_pauses WHERE agent_id = ?1 AND session_id = ?2",
                rusqlite::params![agent_id, session_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(LibreFangError::memory)?;
        Ok(paused.is_some())
    }
}

fn row_from_sql(row: &rusqlite::Row<'_>) -> rusqlite::Result<TurnQueueEntry> {
    let raw_state: String = row.get(7)?;
    let state = QueueState::parse(&raw_state).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            7,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                e.to_string(),
            )),
        )
    })?;
    Ok(TurnQueueEntry {
        id: row.get(0)?,
        admission_id: row.get(1)?,
        agent_id: row.get(2)?,
        session_id: row.get(3)?,
        sender_id: row.get(4)?,
        channel: row.get(5)?,
        body: row.get(6)?,
        state,
        created_at: row.get(8)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migration::run_migrations;

    fn test_pool() -> Pool<SqliteConnectionManager> {
        let manager = SqliteConnectionManager::memory();
        let pool = Pool::builder().max_size(1).build(manager).unwrap();
        run_migrations(&pool.get().unwrap()).unwrap();
        pool
    }

    fn store() -> TurnQueueStore {
        TurnQueueStore::new(test_pool())
    }

    #[test]
    fn pending_or_in_flight_tracks_the_lane_until_it_drains() {
        let store = store();
        assert!(!store.has_pending_or_in_flight("a1", "s1").unwrap());
        let entry = store
            .enqueue("a1", "s1", "user", "dashboard", "one")
            .unwrap();
        assert!(store.has_pending_or_in_flight("a1", "s1").unwrap());
        assert!(!store.has_pending_or_in_flight("a1", "s2").unwrap());
        store.claim_next("a1", "s1").unwrap().expect("head row");
        assert!(
            store.has_pending_or_in_flight("a1", "s1").unwrap(),
            "a claimed row is still ahead of a new message"
        );
        store.mark_lost("a1", &entry.admission_id).unwrap();
        assert!(
            !store.has_pending_or_in_flight("a1", "s1").unwrap(),
            "a lost row never runs, so it must not hold the lane"
        );
    }

    #[test]
    fn enqueue_keeps_fifo_order_per_lane() {
        let store = store();
        let first = store
            .enqueue("a1", "s1", "user", "dashboard", "one")
            .unwrap();
        let second = store
            .enqueue("a1", "s1", "user", "dashboard", "two")
            .unwrap();
        // A different lane must not interleave.
        store
            .enqueue("a1", "s2", "user", "dashboard", "other")
            .unwrap();

        let lane = store.lane("a1", "s1").unwrap();
        assert_eq!(lane.len(), 2);
        assert_eq!(lane[0].id, first.id);
        assert_eq!(lane[1].id, second.id);
        assert_eq!(lane[0].body, "one");
        assert!(lane.iter().all(|e| e.state == QueueState::Pending));
    }

    #[test]
    fn claim_takes_the_head_and_leaves_the_rest_pending() {
        let store = store();
        store
            .enqueue("a1", "s1", "user", "dashboard", "one")
            .unwrap();
        store
            .enqueue("a1", "s1", "user", "dashboard", "two")
            .unwrap();

        let claimed = store.claim_next("a1", "s1").unwrap().expect("a turn");
        assert_eq!(claimed.body, "one");
        assert_eq!(claimed.state, QueueState::InFlight);

        let pending = store.lane("a1", "s1").unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].body, "two");

        // One turn at a time per lane: while the first row is in flight the
        // next one is not claimable, so a second runner cannot serve the lane
        // concurrently (or park on the kernel lock holding a claimed row).
        assert!(store.claim_next("a1", "s1").unwrap().is_none());

        // A stale discard must leave the runner able to complete the turn.
        assert!(!store.discard("a1", &claimed.admission_id).unwrap());
        assert!(store.complete(&claimed.admission_id).unwrap());
        let next = store.claim_next("a1", "s1").unwrap().expect("a turn");
        assert_eq!(next.body, "two");
        assert!(store.claim_next("a1", "s1").unwrap().is_none());
    }

    #[test]
    fn a_paused_lane_accepts_work_but_claims_nothing() {
        let store = store();
        store.pause("a1", "s1").unwrap();
        store
            .enqueue("a1", "s1", "user", "dashboard", "one")
            .unwrap();
        assert!(store.claim_next("a1", "s1").unwrap().is_none());
        assert_eq!(store.lane("a1", "s1").unwrap().len(), 1);

        store.resume("a1", "s1").unwrap();
        assert!(!store.is_paused("a1", "s1").unwrap());
        assert_eq!(
            store.claim_next("a1", "s1").unwrap().expect("a turn").body,
            "one"
        );
    }

    #[test]
    fn pause_is_per_lane() {
        let store = store();
        store.pause("a1", "s1").unwrap();
        store
            .enqueue("a1", "s2", "user", "dashboard", "other")
            .unwrap();
        assert!(store.claim_next("a1", "s2").unwrap().is_some());
    }

    #[test]
    fn complete_and_discard_remove_the_row() {
        let store = store();
        let done = store
            .enqueue("a1", "s1", "user", "dashboard", "done")
            .unwrap();
        let dropped = store
            .enqueue("a1", "s1", "user", "dashboard", "dropped")
            .unwrap();

        assert!(store.complete(&done.admission_id).unwrap());
        assert!(store.discard("a1", &dropped.admission_id).unwrap());
        // Discarding twice is not an error, just a no-op.
        assert!(!store.discard("a1", &dropped.admission_id).unwrap());
        assert!(store.lane("a1", "s1").unwrap().is_empty());
    }

    #[test]
    fn stale_discard_preserves_the_claim_until_the_turn_is_lost() {
        let store = store();
        store.enqueue("a1", "s1", "u", "dashboard", "one").unwrap();
        let second = store.enqueue("a1", "s1", "u", "dashboard", "two").unwrap();
        let cached = store.lane("a1", "s1").unwrap();
        let first = &cached[0].admission_id;

        let claimed = store.claim_next("a1", "s1").unwrap().expect("head");
        assert_eq!(&claimed.admission_id, first);
        assert!(!store.discard("a1", first).unwrap());
        let active = store.list_state("a1", "s1", QueueState::InFlight).unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, claimed.id);
        assert!(store.claim_next("a1", "s1").unwrap().is_none());

        assert!(store.mark_lost("a1", first).unwrap());
        assert!(store.discard("a1", first).unwrap());
        let next = store.claim_next("a1", "s1").unwrap().expect("tail");
        assert_eq!(next.id, second.id);
    }

    #[test]
    fn discard_before_claim_skips_the_discarded_head() {
        let store = store();
        let first = store.enqueue("a1", "s1", "u", "dashboard", "one").unwrap();
        let second = store.enqueue("a1", "s1", "u", "dashboard", "two").unwrap();

        assert!(store.discard("a1", &first.admission_id).unwrap());
        let next = store.claim_next("a1", "s1").unwrap().expect("tail");
        assert_eq!(next.id, second.id);
    }

    #[test]
    fn boot_rewrites_in_flight_to_lost_and_keeps_the_tail() {
        let store = store();
        let first = store
            .enqueue("a1", "s1", "user", "dashboard", "one")
            .unwrap();
        store
            .enqueue("a1", "s1", "user", "dashboard", "two")
            .unwrap();
        let claimed = store.claim_next("a1", "s1").unwrap().expect("a turn");
        assert_eq!(claimed.admission_id, first.admission_id);

        assert_eq!(store.mark_lost_in_flight().unwrap(), 1);

        let lost = store.list_state("a1", "s1", QueueState::Lost).unwrap();
        assert_eq!(lost.len(), 1);
        assert_eq!(lost[0].body, "one");
        // The turn behind it is still pending and keeps its place.
        let pending = store.lane("a1", "s1").unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].body, "two");

        // Discarding the lost row frees the lane without touching the tail.
        store.discard("a1", &lost[0].admission_id).unwrap();
        assert_eq!(store.lane("a1", "s1").unwrap().len(), 1);
    }

    #[test]
    fn requeue_restores_a_claimed_turn_and_mark_lost_demotes_it() {
        let store = store();
        let first = store.enqueue("a1", "s1", "u", "dashboard", "one").unwrap();
        let second = store.enqueue("a1", "s1", "u", "dashboard", "two").unwrap();

        let claimed = store.claim_next("a1", "s1").unwrap().expect("a turn");
        assert_eq!(claimed.admission_id, first.admission_id);
        assert!(store.requeue("a1", &first.admission_id).unwrap());
        // Back at the head of the lane, and nothing is left in flight.
        let lane = store.lane("a1", "s1").unwrap();
        assert_eq!(lane.len(), 2);
        assert_eq!(lane[0].admission_id, first.admission_id);

        // Claim again and demote: the row stays visible as lost, not deleted.
        let claimed = store.claim_next("a1", "s1").unwrap().expect("a turn");
        assert!(store.mark_lost("a1", &claimed.admission_id).unwrap());
        assert!(store.lane("a1", "s1").unwrap().len() == 1);
        let lost = store.list_state("a1", "s1", QueueState::Lost).unwrap();
        assert_eq!(lost.len(), 1);
        assert_eq!(lost[0].admission_id, claimed.admission_id);
        assert_eq!(lost[0].body, "one");
        assert_eq!(
            store.lane("a1", "s1").unwrap()[0].admission_id,
            second.admission_id
        );

        // Scoped by agent: another agent cannot steal the row.
        assert!(!store.requeue("other", &second.admission_id).unwrap());
    }

    #[test]
    fn admission_ids_are_unique_per_enqueue() {
        let store = store();
        let a = store.enqueue("a1", "s1", "u", "dashboard", "x").unwrap();
        let b = store.enqueue("a1", "s1", "u", "dashboard", "x").unwrap();
        assert_ne!(a.admission_id, b.admission_id);
    }
}
