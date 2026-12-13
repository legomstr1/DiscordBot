//! Everything that must survive a restart, in one SQLite file.

use std::{path::Path, sync::Mutex};

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::order::{Cents, Receipt, Unit};

/// Unit states: `open` -> `pending` (claimed, waiting out the delay) -> `sending` -> `sent`,
/// or `unknown` when we can't tell whether Venmo accepted the request.
const SCHEMA: &str = "
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;
CREATE TABLE IF NOT EXISTS seen_emails (email_id TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS orders (
    id INTEGER PRIMARY KEY,
    -- One order per receipt, so a retry can't create a second one to charge for.
    email_id TEXT UNIQUE,
    title TEXT NOT NULL,
    warning TEXT NOT NULL,
    total INTEGER NOT NULL,
    status TEXT NOT NULL DEFAULT 'asked',
    dry_run INTEGER NOT NULL,
    message_id INTEGER
);
CREATE TABLE IF NOT EXISTS units (
    id INTEGER PRIMARY KEY,
    order_id INTEGER NOT NULL REFERENCES orders(id),
    name TEXT NOT NULL,
    detail TEXT NOT NULL,
    owed INTEGER NOT NULL,
    state TEXT NOT NULL DEFAULT 'open',
    user_id INTEGER,
    due_at INTEGER
);
CREATE TABLE IF NOT EXISTS venmo_users (
    discord_id INTEGER PRIMARY KEY,
    username TEXT NOT NULL,
    venmo_id TEXT
);";

pub struct Store(Mutex<Connection>);

#[derive(Debug, Clone)]
pub struct Order {
    pub title: String,
    /// Shown to the owner when asking about the order. Usually empty.
    pub warning: String,
    /// `asked`, then `posted` or `declined`.
    pub status: String,
    pub total: Cents,
    /// Created in test mode. Stays that way even if the bot later goes live.
    pub dry_run: bool,
    pub message_id: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct StoredUnit {
    pub id: i64,
    pub name: String,
    pub detail: String,
    pub owed: Cents,
    pub state: String,
    pub user_id: Option<u64>,
}

/// One person's claims on one order, ready to be requested together.
#[derive(Debug, Clone)]
pub struct Batch {
    pub order_id: i64,
    pub user_id: u64,
    pub units: Vec<StoredUnit>,
}

impl Batch {
    pub fn total(&self) -> Cents {
        self.units.iter().map(|u| u.owed).sum()
    }
    pub fn names(&self) -> String {
        self.units
            .iter()
            .map(|u| u.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

#[derive(Debug, Clone)]
pub struct VenmoUser {
    pub username: String,
    /// Missing when the name was saved during a dry run, so never checked with Venmo.
    pub venmo_id: Option<String>,
}

const UNIT_COLUMNS: &str = "id, name, detail, owed, state, user_id";

fn unit(r: &Row) -> rusqlite::Result<StoredUnit> {
    Ok(StoredUnit {
        id: r.get(0)?,
        name: r.get(1)?,
        detail: r.get(2)?,
        owed: r.get(3)?,
        state: r.get(4)?,
        user_id: r.get::<_, Option<i64>>(5)?.map(|u| u as u64),
    })
}

fn batch(conn: &Connection, order_id: i64, user: i64, state: &str) -> Result<Batch> {
    let units = conn
        .prepare(&format!(
            "SELECT {UNIT_COLUMNS} FROM units
             WHERE order_id = ? AND user_id = ? AND state = ? ORDER BY id"
        ))?
        .query_map(params![order_id, user, state], unit)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Batch {
        order_id,
        user_id: user as u64,
        units,
    })
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        Self::init(Connection::open(path)?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch(SCHEMA)?;
        Ok(Self(Mutex::new(conn)))
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn is_seen(&self, email_id: &str) -> Result<bool> {
        Ok(self
            .conn()
            .prepare("SELECT 1 FROM seen_emails WHERE email_id = ?")?
            .exists([email_id])?)
    }

    pub fn mark_seen(&self, email_id: &str) -> Result<()> {
        self.conn()
            .execute("INSERT OR IGNORE INTO seen_emails VALUES (?)", [email_id])?;
        Ok(())
    }

    pub fn add_order(
        &self,
        email_id: Option<&str>,
        title: &str,
        warning: &str,
        receipt: &Receipt,
        units: &[Unit],
        dry_run: bool,
    ) -> Result<i64> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO orders (email_id, title, warning, total, dry_run) VALUES (?, ?, ?, ?, ?)",
            params![email_id, title, warning, receipt.full_total(), dry_run],
        )?;
        let id = tx.last_insert_rowid();
        for u in units {
            tx.execute(
                "INSERT INTO units (order_id, name, detail, owed) VALUES (?, ?, ?, ?)",
                params![id, u.name, u.detail, u.owed],
            )?;
        }
        tx.commit()?;
        Ok(id)
    }

    pub fn order_for_email(&self, email_id: &str) -> Result<Option<i64>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT id FROM orders WHERE email_id = ?",
                [email_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn order(&self, id: i64) -> Result<Order> {
        Ok(self.conn().query_row(
            "SELECT title, total, message_id, dry_run, warning, status FROM orders WHERE id = ?",
            [id],
            |r| {
                Ok(Order {
                    title: r.get(0)?,
                    warning: r.get(4)?,
                    status: r.get(5)?,
                    total: r.get(1)?,
                    dry_run: r.get(3)?,
                    message_id: r.get::<_, Option<i64>>(2)?.map(|m| m as u64),
                })
            },
        )?)
    }

    pub fn units(&self, order_id: i64) -> Result<Vec<StoredUnit>> {
        let conn = self.conn();
        let mut q = conn.prepare(&format!(
            "SELECT {UNIT_COLUMNS} FROM units WHERE order_id = ? ORDER BY id"
        ))?;
        Ok(q.query_map([order_id], unit)?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Move an order between statuses. Returns false if someone already moved it.
    pub fn advance(&self, id: i64, from: &str, to: &str) -> Result<bool> {
        let n = self.conn().execute(
            "UPDATE orders SET status = ? WHERE id = ? AND status = ?",
            params![to, id, from],
        )?;
        Ok(n == 1)
    }

    /// Approved orders that never reached the channel because the bot stopped. Makes them `asked`
    /// again and returns them.
    pub fn take_unposted(&self) -> Result<Vec<i64>> {
        Ok(self
            .conn()
            .prepare(
                "UPDATE orders SET status = 'asked'
                 WHERE status = 'posted' AND message_id IS NULL RETURNING id",
            )?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_message(&self, id: i64, message_id: u64) -> Result<()> {
        self.conn().execute(
            "UPDATE orders SET message_id = ? WHERE id = ?",
            params![message_id as i64, id],
        )?;
        Ok(())
    }

    /// Make `picked` this user's claims among `offered` (one menu's worth of units), and restart
    /// their countdown. Returns the names of units someone else already has.
    pub fn claim(
        &self,
        order_id: i64,
        offered: &[i64],
        picked: &[i64],
        user: u64,
        due_at: i64,
    ) -> Result<Vec<String>> {
        let user = user as i64;
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        for id in offered.iter().filter(|id| !picked.contains(id)) {
            tx.execute(
                "UPDATE units SET state = 'open', user_id = NULL, due_at = NULL
                 WHERE id = ? AND order_id = ? AND state = 'pending' AND user_id = ?",
                params![id, order_id, user],
            )?;
        }
        let mut taken = Vec::new();
        for id in picked.iter().filter(|id| offered.contains(id)) {
            let n = tx.execute(
                "UPDATE units SET state = 'pending', user_id = ?3
                 WHERE id = ?1 AND order_id = ?2
                   AND (state = 'open' OR (state = 'pending' AND user_id = ?3))",
                params![id, order_id, user],
            )?;
            if n == 0 {
                let other: Option<String> = tx
                    .query_row(
                        "SELECT name FROM units WHERE id = ? AND order_id = ? AND user_id IS NOT ?",
                        params![id, order_id, user],
                        |r| r.get(0),
                    )
                    .optional()?;
                taken.extend(other);
            }
        }
        tx.execute(
            "UPDATE units SET due_at = ? WHERE order_id = ? AND user_id = ? AND state = 'pending'",
            params![due_at, order_id, user],
        )?;
        tx.commit()?;
        Ok(taken)
    }

    /// One person's claims whose delay is over, moved to `sending` so they can't be changed or sent
    /// twice. Taken one at a time, so a crash leaves at most one request in doubt.
    pub fn take_due(&self, now: i64) -> Result<Option<Batch>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let due: Option<(i64, i64)> = tx
            .query_row(
                "SELECT order_id, user_id FROM units WHERE state = 'pending'
                 GROUP BY order_id, user_id HAVING MAX(due_at) <= ?
                 ORDER BY MAX(due_at) LIMIT 1",
                [now],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((order_id, user)) = due else {
            return Ok(None);
        };
        let batch = batch(&tx, order_id, user, "pending")?;
        tx.execute(
            "UPDATE units SET state = 'sending'
             WHERE order_id = ? AND user_id = ? AND state = 'pending'",
            [order_id, user],
        )?;
        tx.commit()?;
        Ok(Some(batch))
    }

    /// Record the outcome of a batch: `sent`, `unknown`, or `open` to release the items.
    pub fn finish(&self, batch: &Batch, state: &str) -> Result<()> {
        let conn = self.conn();
        for u in &batch.units {
            conn.execute(
                "UPDATE units SET state = ?1, due_at = NULL,
                     user_id = CASE WHEN ?1 = 'open' THEN NULL ELSE user_id END
                 WHERE id = ?2 AND state = 'sending'",
                params![state, u.id],
            )?;
        }
        Ok(())
    }

    /// Requests cut off by a crash. They may or may not have reached Venmo, so never resend them.
    /// They stay `sending` until passed to `finish`. Only call this before sending starts.
    pub fn interrupted(&self) -> Result<Vec<Batch>> {
        let conn = self.conn();
        let groups: Vec<(i64, i64)> = conn
            .prepare("SELECT DISTINCT order_id, user_id FROM units WHERE state = 'sending'")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        groups
            .into_iter()
            .map(|(order_id, user)| batch(&conn, order_id, user, "sending"))
            .collect()
    }

    pub fn venmo_user(&self, discord_id: u64) -> Result<Option<VenmoUser>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT username, venmo_id FROM venmo_users WHERE discord_id = ?",
                [discord_id as i64],
                |r| {
                    Ok(VenmoUser {
                        username: r.get(0)?,
                        venmo_id: r.get(1)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn save_venmo_user(&self, discord_id: u64, user: &VenmoUser) -> Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO venmo_users VALUES (?, ?, ?)",
            params![discord_id as i64, user.username, user.venmo_id],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANN: u64 = 1;
    const BOB: u64 = 2;

    fn setup() -> (Store, i64, Vec<i64>) {
        let s = Store::init(Connection::open_in_memory().unwrap()).unwrap();
        let units: Vec<Unit> = ["a", "b", "c"]
            .iter()
            .map(|n| Unit {
                name: (*n).into(),
                detail: String::new(),
                owed: 100,
            })
            .collect();
        let r = Receipt {
            lines: vec![],
            subtotal: 300,
            total: 300,
            discounts: 0,
        };
        let id = s
            .add_order(Some("mail"), "t", "careful", &r, &units, true)
            .unwrap();
        let ids = s.units(id).unwrap().iter().map(|u| u.id).collect();
        (s, id, ids)
    }

    #[test]
    fn claims_made_within_the_delay_become_one_batch() {
        let (s, o, u) = setup();
        s.claim(o, &u[..1], &u[..1], ANN, 100).unwrap();
        s.claim(o, &u[1..], &u[1..2], ANN, 130).unwrap();
        assert!(s.take_due(129).unwrap().is_none());
        let b = s.take_due(130).unwrap().unwrap();
        assert_eq!((b.total(), b.names().as_str()), (200, "a, b"));
        assert!(s.take_due(999).unwrap().is_none(), "must not be sent twice");
    }

    #[test]
    fn an_item_has_one_owner_and_can_be_released() {
        let (s, o, u) = setup();
        s.claim(o, &u, &u[..2], ANN, 10).unwrap();
        assert_eq!(s.claim(o, &u, &u[1..], BOB, 10).unwrap(), ["b"]);
        s.claim(o, &u, &u[..1], ANN, 10).unwrap();
        assert!(s.claim(o, &u, &u[1..], BOB, 10).unwrap().is_empty());
    }

    #[test]
    fn requested_items_are_locked_and_failures_release_them() {
        let (s, o, u) = setup();
        s.claim(o, &u, &u[..1], ANN, 10).unwrap();
        let b = s.take_due(10).unwrap().unwrap();
        s.claim(o, &u, &[], ANN, 20).unwrap();
        assert_eq!(s.units(o).unwrap()[0].state, "sending");
        s.finish(&b, "open").unwrap();
        assert!(s.claim(o, &u, &u[..1], BOB, 30).unwrap().is_empty());
    }

    #[test]
    fn a_crash_leaves_one_request_in_doubt_and_never_resends_it() {
        let (s, o, u) = setup();
        s.claim(o, &u, &u[..1], ANN, 10).unwrap();
        s.claim(o, &u, &u[1..], BOB, 11).unwrap();
        s.take_due(20).unwrap();
        let cut_off = s.interrupted().unwrap();
        assert_eq!(cut_off.len(), 1);
        assert_eq!((cut_off[0].user_id, cut_off[0].total()), (ANN, 100));
        // Still reported after another restart, until it's marked.
        assert_eq!(s.interrupted().unwrap().len(), 1);
        assert_eq!(s.take_due(20).unwrap().unwrap().user_id, BOB);
        s.finish(&cut_off[0], "unknown").unwrap();
        assert_eq!(s.units(o).unwrap()[0].state, "unknown");
        assert!(s.take_due(999).unwrap().is_none());
    }

    #[test]
    fn one_receipt_makes_one_order() {
        let (s, o, _) = setup();
        assert_eq!(s.order_for_email("mail").unwrap(), Some(o));
        assert_eq!(s.order_for_email("other").unwrap(), None);
        let r = Receipt {
            lines: vec![],
            subtotal: 1,
            total: 1,
            discounts: 0,
        };
        assert!(s.add_order(Some("mail"), "t", "", &r, &[], true).is_err());
        // Test orders have no email, and there can be many.
        s.add_order(None, "t", "", &r, &[], true).unwrap();
        s.add_order(None, "t", "", &r, &[], true).unwrap();
    }

    #[test]
    fn an_order_that_was_never_posted_is_asked_about_again() {
        let (s, o, _) = setup();
        assert!(s.take_unposted().unwrap().is_empty());
        assert!(s.advance(o, "asked", "posted").unwrap());
        assert_eq!(s.take_unposted().unwrap(), [o]);
        assert_eq!(s.order(o).unwrap().status, "asked");
        assert!(s.advance(o, "asked", "posted").unwrap());
        s.set_message(o, 5).unwrap();
        assert!(s.take_unposted().unwrap().is_empty());
    }

    #[test]
    fn test_orders_stay_test_orders() {
        let (s, o, _) = setup();
        assert!(s.order(o).unwrap().dry_run);
    }

    #[test]
    fn remembers_venmo_names() {
        let (s, ..) = setup();
        assert!(s.venmo_user(ANN).unwrap().is_none());
        let v = VenmoUser {
            username: "ann".into(),
            venmo_id: Some("9".into()),
        };
        s.save_venmo_user(ANN, &v).unwrap();
        assert_eq!(s.venmo_user(ANN).unwrap().unwrap().username, "ann");
    }
}
