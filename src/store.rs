//! 状態 DB (sqlite)。提案の番号・初出・通知日時・保留と、削除の記録を持つ。消し方は持たない (ADR 0003)

use crate::scan::Item;
use crate::util::{Mode, iso, parse_iso};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Row as SqlRow, params};
use std::path::Path;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS items (
  id INTEGER PRIMARY KEY AUTOINCREMENT,  -- 提案の番号。使い回さない
  key TEXT NOT NULL UNIQUE,              -- kind|target
  scope TEXT NOT NULL,
  state TEXT NOT NULL,                   -- open | gone
  first_seen TEXT NOT NULL,
  last_seen TEXT NOT NULL,
  last_notified TEXT,
  gone_notified INTEGER NOT NULL DEFAULT 0,
  keep_until TEXT,                       -- NULL: 保留なし / '': 無期限 / YYYY-MM-DD
  keep_reason TEXT NOT NULL DEFAULT '',
  data TEXT NOT NULL                     -- Item (JSON)
);
CREATE TABLE IF NOT EXISTS deletions (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  at TEXT NOT NULL,
  mode TEXT NOT NULL,                    -- 本番 | dry-run
  item INTEGER NOT NULL,
  target TEXT NOT NULL,
  bytes INTEGER NOT NULL,
  actor TEXT NOT NULL,
  result TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS runs (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  at TEXT NOT NULL,
  mode TEXT NOT NULL,
  result TEXT NOT NULL
);
"#;

#[derive(Debug, Clone)]
pub struct Row {
    pub id: i64,
    pub item: Item,
    pub open: bool,
    pub first_seen: String,
    pub last_notified: Option<String>,
    pub keep_until: Option<String>,
    pub keep_reason: String,
}

impl Row {
    /// 今日 (YYYY-MM-DD) は保留中か
    pub fn kept(&self, today: &str) -> bool {
        self.keep_until.as_deref().is_some_and(|u| u.is_empty() || u >= today)
    }
}

pub struct Store {
    db: Connection,
}

const COLS: &str = "id, data, state, first_seen, last_notified, keep_until, keep_reason";

fn row(r: &SqlRow) -> rusqlite::Result<Row> {
    let data: String = r.get(1)?;
    let item = serde_json::from_str(&data)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(e)))?;
    Ok(Row {
        id: r.get(0)?,
        item,
        open: r.get::<_, String>(2)? == "open",
        first_seen: r.get(3)?,
        last_notified: r.get(4)?,
        keep_until: r.get(5)?,
        keep_reason: r.get(6)?,
    })
}

impl Store {
    pub fn open(path: &Path) -> Result<Store> {
        let db = Connection::open(path)?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA busy_timeout=10000;")?;
        db.execute_batch(SCHEMA)?;
        Ok(Store { db })
    }

    /// 今回の検出を書き、調べ終えた範囲 (done) で見つからなくなったものを gone にする
    pub fn update(&mut self, items: &[Item], done: &[String], now: i64) -> Result<()> {
        let t = iso(now);
        let tx = self.db.transaction()?;
        for i in items {
            // 消えていたものがまた現れても番号と通知日時は引き継ぐ (大きさの境目で通知を繰り返さない)
            tx.execute(
                "INSERT INTO items (key, scope, state, first_seen, last_seen, data) VALUES (?1, ?2, 'open', ?3, ?3, ?4)
                 ON CONFLICT(key) DO UPDATE SET scope = ?2, last_seen = ?3, data = ?4, gone_notified = 0,
                   first_seen = CASE WHEN state = 'gone' THEN ?3 ELSE first_seen END, state = 'open'",
                params![i.key(), i.scope, t, serde_json::to_string(i)?],
            )?;
        }
        for s in done {
            let open: Vec<(i64, String)> = {
                let mut st = tx.prepare("SELECT id, key FROM items WHERE scope = ?1 AND state = 'open'")?;
                st.query_map([s], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?
            };
            for (id, k) in open {
                if !items.iter().any(|i| i.key() == k) {
                    tx.execute("UPDATE items SET state = 'gone' WHERE id = ?1", [id])?;
                }
            }
        }
        Ok(tx.commit()?)
    }

    fn rows(&self, cond: &str) -> Result<Vec<Row>> {
        let mut st = self.db.prepare(&format!("SELECT {COLS} FROM items WHERE {cond}"))?;
        let mut v: Vec<Row> = st.query_map([], row)?.collect::<rusqlite::Result<_>>()?;
        v.sort_by_key(|r| (std::cmp::Reverse(r.item.bytes), r.id));
        Ok(v)
    }

    pub fn open_items(&self) -> Result<Vec<Row>> {
        self.rows("state = 'open'")
    }

    pub fn get(&self, id: i64) -> Result<Option<Row>> {
        Ok(self.db.query_row(&format!("SELECT {COLS} FROM items WHERE id = ?1"), [id], row).optional()?)
    }

    /// 知らせるもの: まだ知らせていないか、remind 秒以上前に知らせたもの (remind が 0 なら前者だけ)
    pub fn due(&self, remind: i64, now: i64, today: &str) -> Result<Vec<Row>> {
        let mut v = self.open_items()?;
        v.retain(|r| {
            !r.kept(today)
                && match r.last_notified.as_deref().and_then(parse_iso) {
                    None => true,
                    // 毎日の開始時刻のゆらぎで 1 日ずれないよう、1 時間の余裕を持つ
                    Some(t) => remind > 0 && now - t >= remind - 3600,
                }
        });
        Ok(v)
    }

    /// 知らせたものが片付き、まだその報告をしていないもの
    pub fn gone_pending(&self) -> Result<Vec<Row>> {
        self.rows("state = 'gone' AND last_notified IS NOT NULL AND gone_notified = 0")
    }

    pub fn mark_notified(&self, due: &[Row], gone: &[Row], now: i64) -> Result<()> {
        for r in due {
            self.db.execute("UPDATE items SET last_notified = ?2 WHERE id = ?1", params![r.id, iso(now)])?;
        }
        for r in gone {
            self.db.execute("UPDATE items SET gone_notified = 1 WHERE id = ?1", [r.id])?;
        }
        Ok(())
    }

    pub fn mark_gone(&self, id: i64) -> Result<()> {
        self.db.execute("UPDATE items SET state = 'gone' WHERE id = ?1", [id])?;
        Ok(())
    }

    /// until: None で保留をやめる、空なら無期限
    pub fn keep(&self, id: i64, until: Option<&str>, reason: &str) -> Result<()> {
        self.db
            .execute("UPDATE items SET keep_until = ?2, keep_reason = ?3 WHERE id = ?1", params![id, until, reason])?;
        Ok(())
    }

    pub fn record_deletion(&self, m: Mode, r: &Row, bytes: u64, actor: &str, result: &str, now: i64) -> Result<()> {
        self.db.execute(
            "INSERT INTO deletions (at, mode, item, target, bytes, actor, result) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![iso(now), m.label(), r.id, r.item.target, bytes as i64, actor, result],
        )?;
        Ok(())
    }

    /// 新しい順の削除の記録 (日時, 区別, 番号, 対象, バイト, 実行者, 結果)
    #[allow(clippy::type_complexity)]
    pub fn deletions(&self, n: u32) -> Result<Vec<(String, String, i64, String, u64, String, String)>> {
        let mut st = self
            .db
            .prepare("SELECT at, mode, item, target, bytes, actor, result FROM deletions ORDER BY id DESC LIMIT ?1")?;
        let v = st.query_map([n], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get::<_, i64>(4)? as u64, r.get(5)?, r.get(6)?))
        })?;
        Ok(v.collect::<rusqlite::Result<_>>()?)
    }

    pub fn record_run(&self, m: Mode, result: &str, now: i64) -> Result<()> {
        self.db
            .execute("INSERT INTO runs (at, mode, result) VALUES (?1, ?2, ?3)", params![iso(now), m.label(), result])?;
        Ok(())
    }

    pub fn last_run(&self) -> Result<Option<(String, String, String)>> {
        let q = "SELECT at, mode, result FROM runs ORDER BY id DESC LIMIT 1";
        Ok(self.db.query_row(q, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?)
    }
}
