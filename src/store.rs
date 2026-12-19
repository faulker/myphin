//! Encrypted SQLite ledger. On disk: MYPH1 blob. While unlocked: `.workspace.sqlite`.

use std::fs;
use std::path::{Path, PathBuf};

use rand::RngCore;
use rusqlite::{params, Connection, OptionalExtension};
use uuid::Uuid;

use crate::ai::{
    pick_probability, AiExchange, AiSecret, AiSettings, ScoreCombine,
    DEFAULT_PROBABILITY_THRESHOLD, DEFAULT_THRESHOLD, LEGACY_LMR_ID,
};
use crate::crypto::{self, DataKey};
use crate::error::Error;
use crate::providers::{AccountSet, ConnectionSecrets, NormalizedTxn};

const LEDGER_FILE: &str = "ledger.enc";
/// Copy of `ledger.enc` from before a passphrase change. Removed on the next successful unlock.
pub const LEDGER_BACKUP: &str = "ledger.enc.backup";
const LEDGER_BACKUP_TMP: &str = ".ledger.enc.backup.tmp";

/// Seconds a status toast stays up unless the user changes it in Setup → Log.
pub const DEFAULT_STATUS_TIMEOUT_SECS: u64 = 5;
pub const MIN_STATUS_TIMEOUT_SECS: u64 = 1;
pub const MAX_STATUS_TIMEOUT_SECS: u64 = 120;

/// Saved look. Unknown or empty ids fall back to Ledger.
pub const DEFAULT_THEME: &str = "ledger";

/// `(id, label)` in the order Setup lists them.
pub const THEMES: &[(&str, &str)] = &[
    ("ledger", "Ledger"),
    ("ink", "Ink"),
    ("paper", "Paper"),
    ("newsprint", "Newsprint"),
];

/// Screen shown when a ledger unlocks. Unknown ids fall back to Budget.
pub const DEFAULT_OPEN_SCREEN: &str = "month";

/// `(id, label)` for the opening-screen setting. `month` is the Budget tab.
pub const OPEN_SCREENS: &[(&str, &str)] = &[
    ("month", "Budget"),
    ("activity", "Activity"),
    ("categories", "Categories & Rules"),
];

/// Activity chip the list opens on. Unknown ids fall back to All.
pub const DEFAULT_ACTIVITY_SCOPE: &str = "all";

/// `(id, label)` for the Activity opening chip.
pub const ACTIVITY_SCOPES: &[(&str, &str)] = &[
    ("uncategorized", "Uncategorized"),
    ("all", "All"),
    ("ai", "AI"),
    ("excluded", "Excluded"),
];

pub struct Store {
    conn: Connection,
    data_dir: PathBuf,
    key: DataKey,
    salt: [u8; 16],
}

impl Store {
    /// Create a new ledger in `dir`, or unlock an existing one.
    pub fn open(dir: &Path, passphrase: &str) -> Result<Self, Error> {
        fs::create_dir_all(dir)?;
        let path = dir.join(LEDGER_FILE);
        if path.exists() {
            Self::unlock(dir, passphrase)
        } else {
            Self::create(dir, passphrase)
        }
    }

    fn workspace(dir: &Path) -> PathBuf {
        dir.join(".workspace.sqlite")
    }

    fn create(dir: &Path, passphrase: &str) -> Result<Self, Error> {
        let mut salt = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut salt);
        let key = crypto::derive_key(passphrase, &salt)?;
        let wp = Self::workspace(dir);
        let _ = fs::remove_file(&wp);
        let conn = Connection::open(&wp)?;
        migrate(&conn)?;
        let store = Self {
            conn,
            data_dir: dir.to_path_buf(),
            key,
            salt,
        };
        store.persist()?;
        Ok(store)
    }

    fn unlock(dir: &Path, passphrase: &str) -> Result<Self, Error> {
        let blob = fs::read(dir.join(LEDGER_FILE))?;
        let dec = crypto::decrypt(passphrase, &blob)?;
        let wp = Self::workspace(dir);
        fs::write(&wp, &dec.plaintext)?;
        let conn = Connection::open(&wp)?;
        migrate(&conn)?;
        // A passphrase change leaves the previous ledger on disk until this unlock works.
        discard_passphrase_backup(dir)?;
        Ok(Self {
            conn,
            data_dir: dir.to_path_buf(),
            key: dec.key.clone(),
            salt: dec.salt,
        })
    }

    pub fn persist(&self) -> Result<(), Error> {
        self.write_ledger(&self.key, &self.salt)
    }

    /// Replace the passphrase and re-encrypt `ledger.enc`. `current` must be the one that
    /// unlocked this ledger. The previous file is kept as `ledger.enc.backup` until a later
    /// unlock succeeds. The in-memory key stays put until the new file is in place.
    pub fn change_passphrase(&mut self, current: &str, new: &str) -> Result<(), Error> {
        if new.is_empty() {
            return Err(Error::user("Enter a new passphrase."));
        }
        let current_key = crypto::derive_key(current, &self.salt)?;
        if !current_key.same_as(&self.key) {
            return Err(Error::user("Current passphrase is wrong."));
        }
        if current == new {
            return Err(Error::user(
                "New passphrase is the same as the current one.",
            ));
        }
        // Flush first so the backup matches this session, still under the current passphrase.
        self.persist()?;
        let snap = self.data_dir.join(LEDGER_BACKUP_TMP);
        if let Err(err) = fs::copy(self.data_dir.join(LEDGER_FILE), &snap) {
            let _ = fs::remove_file(&snap);
            return Err(err.into());
        }
        let mut salt = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut salt);
        let key = crypto::derive_key(new, &salt)?;
        if let Err(err) = self.write_ledger(&key, &salt) {
            let _ = fs::remove_file(&snap);
            return Err(err);
        }
        self.key = key;
        self.salt = salt;
        // Install the backup only after the new ledger is in place, so a failed rewrite
        // leaves any previous backup alone.
        fs::rename(&snap, self.data_dir.join(LEDGER_BACKUP))?;
        Ok(())
    }

    /// Encrypt the live database and atomically replace `ledger.enc`.
    fn write_ledger(&self, key: &DataKey, salt: &[u8; 16]) -> Result<(), Error> {
        let dump = self
            .data_dir
            .join(format!(".dump-{}.sqlite", Uuid::new_v4()));
        self.conn
            .execute("VACUUM INTO ?1", params![dump.to_str().unwrap()])?;
        let plaintext = fs::read(&dump)?;
        let _ = fs::remove_file(&dump);
        let enc = crypto::encrypt_existing(key, salt, &plaintext)?;
        let tmp_enc = self.data_dir.join(format!(".enc-{}.tmp", Uuid::new_v4()));
        fs::write(&tmp_enc, &enc)?;
        fs::rename(&tmp_enc, self.data_dir.join(LEDGER_FILE))?;
        Ok(())
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn add_connection(
        &self,
        source_id: &str,
        name: &str,
        secrets: &ConnectionSecrets,
    ) -> Result<String, Error> {
        let id = Uuid::new_v4().to_string();
        self.conn.execute(
            "INSERT INTO connections (id, source_id, name, secrets, created_at) VALUES (?1, ?2, ?3, ?4, unixepoch())",
            params![id, source_id, name, secrets.inner],
        )?;
        self.persist()?;
        Ok(id)
    }

    /// Swap in fresh credentials (from a new setup token) for an existing connection. Accounts,
    /// transactions, and edits stay, since they are keyed by connection id and the bank's account ids.
    pub fn replace_connection_secrets(
        &self,
        connection_id: &str,
        secrets: &ConnectionSecrets,
    ) -> Result<(), Error> {
        let n = self.conn.execute(
            "UPDATE connections SET secrets=?2, last_error=NULL WHERE id=?1",
            params![connection_id, secrets.inner],
        )?;
        if n == 0 {
            return Err(Error::user("That connection is gone."));
        }
        self.persist()?;
        Ok(())
    }

    pub fn connection_secrets(&self, connection_id: &str) -> Result<ConnectionSecrets, Error> {
        let inner: String = self.conn.query_row(
            "SELECT secrets FROM connections WHERE id = ?1",
            params![connection_id],
            |r| r.get(0),
        )?;
        Ok(ConnectionSecrets { inner })
    }

    /// AI settings, with defaults for anything not saved yet. The key sits in the ledger like
    /// SimpleFIN Access URLs do: encrypted at rest, never logged.
    pub fn ai_settings(&self) -> Result<AiSettings, Error> {
        let get = |key: &str| -> Result<Option<String>, Error> {
            Ok(self
                .conn
                .query_row("SELECT value FROM meta WHERE key=?1", params![key], |r| {
                    r.get(0)
                })
                .optional()?)
        };
        let provider = get("ai_provider")?.filter(|p| !p.is_empty()).map(|p| {
            if p == LEGACY_LMR_ID {
                "lmr".to_string()
            } else {
                p
            }
        });
        let api_key = AiSecret(get("ai_api_key")?.unwrap_or_default());
        let threshold = get("ai_threshold")?
            .and_then(|v| v.parse::<f64>().ok())
            .map(|t| t.clamp(0.0, 1.0))
            .unwrap_or(DEFAULT_THRESHOLD);
        let use_confidence = get("ai_use_confidence")?.as_deref() != Some("0");
        let use_probability = get("ai_use_probability")?.as_deref() == Some("1");
        let probability_threshold = get("ai_probability_threshold")?
            .and_then(|v| v.parse::<f64>().ok())
            .map(|t| t.clamp(0.0, 1.0))
            .unwrap_or(DEFAULT_PROBABILITY_THRESHOLD);
        let combine = get("ai_combine")?
            .map(|c| ScoreCombine::parse(&c))
            .unwrap_or_default();
        let after_sync = get("ai_after_sync")?.as_deref() == Some("1");
        let endpoint = get("ai_endpoint")?.filter(|e| !e.trim().is_empty());
        let ca_cert = get("ai_ca_cert")?.filter(|c| !c.trim().is_empty());
        let model = get("ai_model")?.filter(|m| !m.trim().is_empty());
        Ok(AiSettings {
            provider,
            api_key,
            endpoint,
            ca_cert,
            model,
            use_confidence,
            threshold,
            use_probability,
            probability_threshold,
            combine,
            after_sync,
        })
    }

    /// Save the AI settings. When the AI itself changes (provider, key, server URL,
    /// certificate, or model), uncategorized rows it already tried become eligible again.
    pub fn set_ai_settings(&self, settings: &AiSettings) -> Result<(), Error> {
        let old = self.ai_settings()?;
        let norm = |v: &Option<String>| v.as_deref().unwrap_or("").trim().to_string();
        let ai_changed = old.provider != settings.provider
            || old.api_key.0.trim() != settings.api_key.0.trim()
            || norm(&old.endpoint) != norm(&settings.endpoint)
            || norm(&old.ca_cert) != norm(&settings.ca_cert)
            || norm(&old.model) != norm(&settings.model);
        let pairs = [
            ("ai_provider", settings.provider.clone().unwrap_or_default()),
            ("ai_api_key", settings.api_key.0.trim().to_string()),
            (
                "ai_threshold",
                format!("{:.4}", settings.threshold.clamp(0.0, 1.0)),
            ),
            (
                "ai_use_confidence",
                if settings.use_confidence { "1" } else { "0" }.to_string(),
            ),
            (
                "ai_use_probability",
                if settings.use_probability { "1" } else { "0" }.to_string(),
            ),
            (
                "ai_probability_threshold",
                format!("{:.4}", settings.probability_threshold.clamp(0.0, 1.0)),
            ),
            ("ai_combine", settings.combine.as_str().to_string()),
            (
                "ai_after_sync",
                if settings.after_sync { "1" } else { "0" }.to_string(),
            ),
            (
                "ai_endpoint",
                settings
                    .endpoint
                    .as_deref()
                    .unwrap_or("")
                    .trim()
                    .to_string(),
            ),
            (
                "ai_ca_cert",
                settings.ca_cert.as_deref().unwrap_or("").trim().to_string(),
            ),
            (
                "ai_model",
                settings.model.as_deref().unwrap_or("").trim().to_string(),
            ),
        ];
        for (k, v) in pairs {
            self.conn.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                params![k, v],
            )?;
        }
        if ai_changed {
            self.reset_ai_attempts()?;
        }
        self.persist()
    }

    /// Whether debug views are on: raw bank data and AI traces on each transaction.
    pub fn debug_enabled(&self) -> Result<bool, Error> {
        let v: Option<String> = self
            .conn
            .query_row("SELECT value FROM meta WHERE key='debug'", [], |r| r.get(0))
            .optional()?;
        Ok(v.as_deref() == Some("1"))
    }

    /// Turn the debug views on or off.
    pub fn set_debug_enabled(&self, on: bool) -> Result<(), Error> {
        self.conn.execute(
            "INSERT INTO meta (key, value) VALUES ('debug', ?1)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![if on { "1" } else { "0" }],
        )?;
        self.persist()
    }

    /// How long a status toast stays up, in seconds. Falls back to the default when nothing
    /// is saved or the saved value does not parse.
    pub fn status_timeout_secs(&self) -> Result<u64, Error> {
        let v: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM meta WHERE key='status_timeout_secs'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(v.and_then(|v| v.parse().ok())
            .filter(|s| (MIN_STATUS_TIMEOUT_SECS..=MAX_STATUS_TIMEOUT_SECS).contains(s))
            .unwrap_or(DEFAULT_STATUS_TIMEOUT_SECS))
    }

    /// Save the toast timeout. Rejects anything outside 1..=120 seconds.
    pub fn set_status_timeout_secs(&self, secs: u64) -> Result<(), Error> {
        if !(MIN_STATUS_TIMEOUT_SECS..=MAX_STATUS_TIMEOUT_SECS).contains(&secs) {
            return Err(Error::user(format!(
                "Status timeout must be {MIN_STATUS_TIMEOUT_SECS} to {MAX_STATUS_TIMEOUT_SECS} seconds."
            )));
        }
        self.conn.execute(
            "INSERT INTO meta (key, value) VALUES ('status_timeout_secs', ?1)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![secs.to_string()],
        )?;
        self.persist()
    }

    /// The saved theme id. Falls back to Ledger when nothing is saved or the value is unknown.
    pub fn theme(&self) -> Result<String, Error> {
        let v: Option<String> = self
            .conn
            .query_row("SELECT value FROM meta WHERE key='theme'", [], |r| r.get(0))
            .optional()?;
        Ok(match v.as_deref() {
            Some(id) if THEMES.iter().any(|(k, _)| *k == id) => id.to_string(),
            _ => DEFAULT_THEME.to_string(),
        })
    }

    /// Save the theme. Rejects an id that is not one of [`THEMES`].
    pub fn set_theme(&self, id: &str) -> Result<(), Error> {
        if !THEMES.iter().any(|(k, _)| *k == id) {
            return Err(Error::user("Unknown theme."));
        }
        self.conn.execute(
            "INSERT INTO meta (key, value) VALUES ('theme', ?1)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![id],
        )?;
        self.persist()
    }

    /// Which screen opens when this ledger unlocks. Unknown or empty values fall back to Budget.
    pub fn open_screen(&self) -> Result<String, Error> {
        self.meta_choice("open_screen", OPEN_SCREENS, DEFAULT_OPEN_SCREEN)
    }

    /// Save the opening screen. Rejects an id that is not one of [`OPEN_SCREENS`].
    pub fn set_open_screen(&self, id: &str) -> Result<(), Error> {
        self.set_meta_choice("open_screen", id, OPEN_SCREENS, "Unknown opening screen.")
    }

    /// Which Activity chip the list opens on. Unknown or empty values fall back to All.
    pub fn activity_scope(&self) -> Result<String, Error> {
        self.meta_choice("activity_scope", ACTIVITY_SCOPES, DEFAULT_ACTIVITY_SCOPE)
    }

    /// Save the Activity opening chip. Rejects an id that is not one of [`ACTIVITY_SCOPES`].
    pub fn set_activity_scope(&self, id: &str) -> Result<(), Error> {
        self.set_meta_choice(
            "activity_scope",
            id,
            ACTIVITY_SCOPES,
            "Unknown activity filter.",
        )
    }

    /// A saved id from `choices`, or `default` when the row is missing or not in the list.
    fn meta_choice(
        &self,
        key: &str,
        choices: &[(&str, &str)],
        default: &str,
    ) -> Result<String, Error> {
        let v: Option<String> = self
            .conn
            .query_row("SELECT value FROM meta WHERE key=?1", params![key], |r| {
                r.get(0)
            })
            .optional()?;
        Ok(match v.as_deref() {
            Some(id) if choices.iter().any(|(k, _)| *k == id) => id.to_string(),
            _ => default.to_string(),
        })
    }

    /// Write `id` under `key` when it is one of `choices`.
    fn set_meta_choice(
        &self,
        key: &str,
        id: &str,
        choices: &[(&str, &str)],
        unknown: &str,
    ) -> Result<(), Error> {
        if !choices.iter().any(|(k, _)| *k == id) {
            return Err(Error::user(unknown));
        }
        self.conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, id],
        )?;
        self.persist()
    }

    /// The bank's JSON for one transaction and its account, pretty-printed, or `None` for a
    /// row that is gone. A split line has no raw copy of its own, so it shows its parent's.
    /// Either part is `None` when the row was imported before raw data was kept.
    pub fn raw_transaction(&self, txn_id: &str) -> Result<Option<RawTxnData>, Error> {
        let row: Option<(Option<String>, Option<String>)> = self
            .conn
            .query_row(
                "SELECT COALESCE(t.raw_json, p.raw_json), a.raw_json
                 FROM transactions t
                 JOIN accounts a ON a.id = t.account_id
                 LEFT JOIN transactions p ON p.id = t.parent_id
                 WHERE t.id=?1",
                params![txn_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row.map(|(txn, account)| RawTxnData {
            transaction: txn.map(|j| pretty_json(&j)),
            account: account.map(|j| pretty_json(&j)),
        }))
    }

    pub fn list_connections(&self) -> Result<Vec<ConnectionRow>, Error> {
        let mut stmt = self.conn.prepare(
            "SELECT id, source_id, name, last_sync_at, last_error FROM connections ORDER BY created_at",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(ConnectionRow {
                id: r.get(0)?,
                source_id: r.get(1)?,
                name: r.get(2)?,
                last_sync_at: r.get(3)?,
                last_error: r.get(4)?,
            })
        })?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }

    /// Remove a connection with its accounts and transactions. Tombstones for it go too,
    /// so re-adding the same bank later re-imports everything.
    pub fn delete_connection(&self, connection_id: &str) -> Result<(), Error> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM transactions WHERE account_id IN (SELECT id FROM accounts WHERE connection_id=?1)",
            params![connection_id],
        )?;
        tx.execute(
            "DELETE FROM accounts WHERE connection_id=?1",
            params![connection_id],
        )?;
        tx.execute(
            "DELETE FROM tombstones WHERE connection_id=?1",
            params![connection_id],
        )?;
        let n = tx.execute(
            "DELETE FROM connections WHERE id=?1",
            params![connection_id],
        )?;
        tx.commit()?;
        if n == 0 {
            return Err(Error::user("That connection is gone."));
        }
        self.persist()?;
        Ok(())
    }

    pub fn set_sync_result(&self, connection_id: &str, error: Option<&str>) -> Result<(), Error> {
        self.conn.execute(
            "UPDATE connections SET last_sync_at = unixepoch(), last_error = ?2 WHERE id = ?1",
            params![connection_id, error],
        )?;
        self.persist()?;
        Ok(())
    }

    pub fn upsert_imported(
        &self,
        connection_id: &str,
        set: &AccountSet,
    ) -> Result<ImportStats, Error> {
        let mut stats = ImportStats::default();
        for acc in &set.accounts {
            let account_id = self.upsert_account(connection_id, acc)?;
            for txn in &acc.transactions {
                match self.import_txn(connection_id, &account_id, &acc.remote_id, txn)? {
                    ImportAction::Inserted => stats.inserted += 1,
                    ImportAction::Updated => stats.updated += 1,
                    ImportAction::SkippedTombstone => stats.skipped_tombstone += 1,
                    ImportAction::MatchedPending => stats.matched_pending += 1,
                }
            }
        }
        self.persist()?;
        Ok(stats)
    }

    fn upsert_account(
        &self,
        connection_id: &str,
        acc: &crate::providers::NormalizedAccount,
    ) -> Result<String, Error> {
        let existing: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM accounts WHERE connection_id = ?1 AND remote_id = ?2",
                params![connection_id, acc.remote_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = existing {
            self.conn.execute(
                "UPDATE accounts SET name=?2, currency=?3, balance_cents=?4, available_cents=?5, balance_date=?6, raw_json=?7, institution=?8 WHERE id=?1",
                params![id, acc.name, acc.currency, acc.balance_cents, acc.available_cents, acc.balance_date, acc.raw, acc.institution],
            )?;
            Ok(id)
        } else {
            let id = Uuid::new_v4().to_string();
            self.conn.execute(
                "INSERT INTO accounts (id, connection_id, remote_id, name, currency, balance_cents, available_cents, balance_date, raw_json, institution)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                params![
                    id,
                    connection_id,
                    acc.remote_id,
                    acc.name,
                    acc.currency,
                    acc.balance_cents,
                    acc.available_cents,
                    acc.balance_date,
                    acc.raw,
                    acc.institution
                ],
            )?;
            Ok(id)
        }
    }

    fn import_txn(
        &self,
        connection_id: &str,
        account_id: &str,
        remote_account_id: &str,
        txn: &NormalizedTxn,
    ) -> Result<ImportAction, Error> {
        let tomb: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM tombstones WHERE connection_id=?1 AND remote_account_id=?2 AND remote_txn_id=?3",
                params![connection_id, remote_account_id, txn.remote_id],
                |r| r.get(0),
            )
            .optional()?;
        if tomb.is_some() {
            return Ok(ImportAction::SkippedTombstone);
        }

        let existing: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM transactions WHERE account_id=?1 AND remote_id=?2 AND parent_id IS NULL",
                params![account_id, txn.remote_id],
                |r| r.get(0),
            )
            .optional()?;

        if let Some(id) = existing {
            // Keep user overrides; only refresh bank originals.
            self.conn.execute(
                "UPDATE transactions SET posted_at=?2, transacted_at=?3, amount_cents=?4, description=?5, pending=?6, raw_json=?7
                 WHERE id=?1",
                params![
                    id,
                    txn.posted,
                    txn.transacted_at,
                    txn.amount_cents,
                    txn.description,
                    txn.pending as i64,
                    txn.raw
                ],
            )?;
            return Ok(ImportAction::Updated);
        }

        if !txn.pending {
            if let Some(pending_id) = self.find_pending_match(account_id, txn)? {
                self.conn.execute(
                    "UPDATE transactions SET remote_id=?2, posted_at=?3, transacted_at=?4, amount_cents=?5, description=?6, pending=0, raw_json=?7 WHERE id=?1",
                    params![
                        pending_id,
                        txn.remote_id,
                        txn.posted,
                        txn.transacted_at,
                        txn.amount_cents,
                        txn.description,
                        txn.raw
                    ],
                )?;
                return Ok(ImportAction::MatchedPending);
            }
        }

        let id = Uuid::new_v4().to_string();
        self.conn.execute(
            "INSERT INTO transactions (
                id, account_id, remote_id, posted_at, transacted_at, amount_cents, description, pending, raw_json
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                id,
                account_id,
                txn.remote_id,
                txn.posted,
                txn.transacted_at,
                txn.amount_cents,
                txn.description,
                txn.pending as i64,
                txn.raw
            ],
        )?;
        Ok(ImportAction::Inserted)
    }

    fn find_pending_match(
        &self,
        account_id: &str,
        txn: &NormalizedTxn,
    ) -> Result<Option<String>, Error> {
        let normalized = crate::domain::normalize_payee(&txn.description);
        let mut stmt = self.conn.prepare(
            "SELECT id, description, posted_at FROM transactions
             WHERE account_id=?1 AND pending=1 AND deleted=0 AND parent_id IS NULL AND amount_cents=?2",
        )?;
        let mut rows = stmt.query(params![account_id, txn.amount_cents])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let desc: String = row.get(1)?;
            let posted: i64 = row.get(2)?;
            if crate::domain::normalize_payee(&desc) == normalized {
                let window = 14 * 86400;
                if (posted - txn.posted).abs() <= window || posted == 0 || txn.posted == 0 {
                    return Ok(Some(id));
                }
            }
        }
        Ok(None)
    }

    pub fn tombstone_and_delete(&self, txn_id: &str) -> Result<(), Error> {
        let row: Option<(String, String, String)> = self
            .conn
            .query_row(
                "SELECT t.remote_id, a.remote_id, a.connection_id
                 FROM transactions t JOIN accounts a ON a.id = t.account_id
                 WHERE t.id = ?1",
                params![txn_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((remote_txn, remote_acct, conn_id)) = row {
            self.conn.execute(
                "INSERT OR IGNORE INTO tombstones (connection_id, remote_account_id, remote_txn_id) VALUES (?1,?2,?3)",
                params![conn_id, remote_acct, remote_txn],
            )?;
        }
        self.conn.execute(
            "UPDATE transactions SET deleted=1 WHERE id=?1 OR parent_id=?1",
            params![txn_id],
        )?;
        self.persist()?;
        Ok(())
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = self.persist();
        let _ = fs::remove_file(Self::workspace(&self.data_dir));
    }
}

/// Remove the pre-change ledger. A missing file is fine. A failed delete is not: the old
/// passphrase would keep working on a leftover copy.
fn discard_passphrase_backup(dir: &Path) -> Result<(), Error> {
    for name in [LEDGER_BACKUP, LEDGER_BACKUP_TMP] {
        match fs::remove_file(dir.join(name)) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

fn migrate(conn: &Connection) -> Result<(), Error> {
    conn.execute_batch(
        r#"
        PRAGMA foreign_keys = ON;
        CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS connections (
            id TEXT PRIMARY KEY,
            source_id TEXT NOT NULL,
            name TEXT NOT NULL,
            secrets TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            last_sync_at INTEGER,
            last_error TEXT
        );
        CREATE TABLE IF NOT EXISTS accounts (
            id TEXT PRIMARY KEY,
            connection_id TEXT NOT NULL REFERENCES connections(id),
            remote_id TEXT NOT NULL,
            name TEXT NOT NULL,
            currency TEXT NOT NULL,
            balance_cents INTEGER NOT NULL,
            available_cents INTEGER,
            balance_date INTEGER,
            hidden INTEGER NOT NULL DEFAULT 0,
            UNIQUE(connection_id, remote_id)
        );
        CREATE TABLE IF NOT EXISTS categories (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            sort_order INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS transactions (
            id TEXT PRIMARY KEY,
            account_id TEXT NOT NULL REFERENCES accounts(id),
            remote_id TEXT NOT NULL,
            posted_at INTEGER NOT NULL,
            transacted_at INTEGER,
            amount_cents INTEGER NOT NULL,
            description TEXT NOT NULL,
            pending INTEGER NOT NULL DEFAULT 0,
            user_payee TEXT,
            user_posted_at INTEGER,
            user_amount_cents INTEGER,
            notes TEXT,
            category_id TEXT REFERENCES categories(id),
            excluded INTEGER NOT NULL DEFAULT 0,
            deleted INTEGER NOT NULL DEFAULT 0,
            transfer_peer_id TEXT,
            transfer_account_id TEXT,
            parent_id TEXT,
            categorized_by TEXT,
            is_income INTEGER NOT NULL DEFAULT 0,
            UNIQUE(account_id, remote_id)
        );
        CREATE TABLE IF NOT EXISTS tombstones (
            connection_id TEXT NOT NULL,
            remote_account_id TEXT NOT NULL,
            remote_txn_id TEXT NOT NULL,
            PRIMARY KEY (connection_id, remote_account_id, remote_txn_id)
        );
        CREATE TABLE IF NOT EXISTS budgets (
            category_id TEXT NOT NULL REFERENCES categories(id),
            year INTEGER NOT NULL,
            month INTEGER NOT NULL,
            cap_cents INTEGER NOT NULL,
            PRIMARY KEY (category_id, year, month)
        );
        CREATE TABLE IF NOT EXISTS rules (
            id TEXT PRIMARY KEY,
            priority INTEGER NOT NULL,
            description_pattern TEXT,
            description_regex TEXT,
            amount_min_cents INTEGER,
            amount_max_cents INTEGER,
            account_id TEXT,
            category_id TEXT REFERENCES categories(id),
            enabled INTEGER NOT NULL DEFAULT 1,
            action TEXT NOT NULL DEFAULT 'category'
        );
        CREATE TABLE IF NOT EXISTS payee_memory (
            normalized_payee TEXT PRIMARY KEY,
            category_id TEXT NOT NULL REFERENCES categories(id)
        );
        INSERT OR IGNORE INTO meta (key, value) VALUES ('schema', '3');
        "#,
    )?;
    migrate_v2(conn)?;
    migrate_v3(conn)?;
    migrate_v4(conn)?;
    migrate_v5(conn)?;
    migrate_v6(conn)?;
    migrate_v7(conn)?;
    migrate_v8(conn)?;
    migrate_v9(conn)?;
    migrate_v10(conn)?;
    migrate_v11(conn)?;
    Ok(())
}

/// True when `table` already has a column named `column`.
fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool, Error> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let names: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .filter_map(|r| r.ok())
        .collect();
    Ok(names.iter().any(|n| n == column))
}

/// Schema 1 → 2: hidden accounts, income flag, and rule actions (rules.category_id becomes
/// nullable, which SQLite can only do by rebuilding the table). Each step is idempotent.
fn migrate_v2(conn: &Connection) -> Result<(), Error> {
    if !has_column(conn, "accounts", "hidden")? {
        conn.execute_batch("ALTER TABLE accounts ADD COLUMN hidden INTEGER NOT NULL DEFAULT 0;")?;
    }
    if !has_column(conn, "transactions", "is_income")? {
        conn.execute_batch(
            "ALTER TABLE transactions ADD COLUMN is_income INTEGER NOT NULL DEFAULT 0;",
        )?;
    }
    if !has_column(conn, "rules", "action")? {
        conn.execute_batch(
            r#"
            BEGIN;
            CREATE TABLE rules_v2 (
                id TEXT PRIMARY KEY,
                priority INTEGER NOT NULL,
                description_contains TEXT,
                description_regex TEXT,
                amount_min_cents INTEGER,
                amount_max_cents INTEGER,
                account_id TEXT,
                category_id TEXT REFERENCES categories(id),
                enabled INTEGER NOT NULL DEFAULT 1,
                action TEXT NOT NULL DEFAULT 'category'
            );
            INSERT INTO rules_v2 (id, priority, description_contains, description_regex, amount_min_cents, amount_max_cents, account_id, category_id, enabled)
              SELECT id, priority, description_contains, description_regex, amount_min_cents, amount_max_cents, account_id, category_id, enabled FROM rules;
            DROP TABLE rules;
            ALTER TABLE rules_v2 RENAME TO rules;
            COMMIT;
            "#,
        )?;
    }
    conn.execute("UPDATE meta SET value='2' WHERE key='schema'", [])?;
    Ok(())
}

/// Schema 2 → 3: rule phrases become wildcard patterns matched against the whole description.
/// The column is renamed and every existing "contains" phrase is wrapped in `*` so it keeps
/// matching the same rows. Idempotent: skipped once the column has its new name.
fn migrate_v3(conn: &Connection) -> Result<(), Error> {
    if has_column(conn, "rules", "description_contains")? {
        conn.execute_batch(
            r#"
            BEGIN;
            ALTER TABLE rules RENAME COLUMN description_contains TO description_pattern;
            UPDATE rules SET description_pattern = '*' || description_pattern || '*'
              WHERE description_pattern IS NOT NULL AND description_pattern != '';
            COMMIT;
            "#,
        )?;
    }
    conn.execute("UPDATE meta SET value='3' WHERE key='schema'", [])?;
    Ok(())
}

/// Schema 3 → 4: transfers can carry a kind (`card` or `loan` payment) so credit card and loan
/// payments are labelled as such while still being ignored by the budget. Idempotent.
fn migrate_v4(conn: &Connection) -> Result<(), Error> {
    if !has_column(conn, "transactions", "transfer_kind")? {
        conn.execute_batch("ALTER TABLE transactions ADD COLUMN transfer_kind TEXT;")?;
    }
    conn.execute("UPDATE meta SET value='4' WHERE key='schema'", [])?;
    Ok(())
}

/// Schema 4 → 5: categories carry a description (context for AI categorization) and
/// `ai_answers` caches one AI answer per normalized payee so a payee is asked once. Idempotent.
fn migrate_v5(conn: &Connection) -> Result<(), Error> {
    if !has_column(conn, "categories", "description")? {
        conn.execute_batch("ALTER TABLE categories ADD COLUMN description TEXT;")?;
    }
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS ai_answers (
            normalized_payee TEXT PRIMARY KEY,
            category_id TEXT,
            confidence REAL NOT NULL,
            provider TEXT NOT NULL,
            asked_at INTEGER NOT NULL
        );",
    )?;
    conn.execute("UPDATE meta SET value='5' WHERE key='schema'", [])?;
    Ok(())
}

/// Schema 5 → 6: accounts and transactions keep the source's JSON object verbatim
/// (`raw_json`, filled on the next sync), and `ai_answers` keeps what was sent to the provider
/// and what came back (`exchanges`, a JSON array of `AiExchange`). Idempotent.
fn migrate_v6(conn: &Connection) -> Result<(), Error> {
    if !has_column(conn, "accounts", "raw_json")? {
        conn.execute_batch("ALTER TABLE accounts ADD COLUMN raw_json TEXT;")?;
    }
    if !has_column(conn, "transactions", "raw_json")? {
        conn.execute_batch("ALTER TABLE transactions ADD COLUMN raw_json TEXT;")?;
    }
    if !has_column(conn, "ai_answers", "exchanges")? {
        conn.execute_batch("ALTER TABLE ai_answers ADD COLUMN exchanges TEXT;")?;
    }
    conn.execute("UPDATE meta SET value='6' WHERE key='schema'", [])?;
    Ok(())
}

/// Schema 6 → 7: a failed AI call is remembered. `transactions.ai_failed_at` marks rows whose
/// last AI attempt errored (skipped by the after-sync pass), and `ai_answers.error` keeps the
/// sanitized error with its exchanges so the trace can show what went wrong. Idempotent.
fn migrate_v7(conn: &Connection) -> Result<(), Error> {
    if !has_column(conn, "transactions", "ai_failed_at")? {
        conn.execute_batch("ALTER TABLE transactions ADD COLUMN ai_failed_at INTEGER;")?;
    }
    if !has_column(conn, "ai_answers", "error")? {
        conn.execute_batch("ALTER TABLE ai_answers ADD COLUMN error TEXT;")?;
    }
    conn.execute("UPDATE meta SET value='7' WHERE key='schema'", [])?;
    Ok(())
}

/// Schema 7 → 8: a category may sit under one top-level parent (`parent_id`) and may be kept
/// out of the budget (`in_budget = 0`: no cap, not on Month, not in the month's spent).
/// Existing rows stay top-level and in budget. Idempotent.
fn migrate_v8(conn: &Connection) -> Result<(), Error> {
    if !has_column(conn, "categories", "parent_id")? {
        conn.execute_batch(
            "ALTER TABLE categories ADD COLUMN parent_id TEXT REFERENCES categories(id);",
        )?;
    }
    if !has_column(conn, "categories", "in_budget")? {
        conn.execute_batch(
            "ALTER TABLE categories ADD COLUMN in_budget INTEGER NOT NULL DEFAULT 1;",
        )?;
    }
    conn.execute("UPDATE meta SET value='8' WHERE key='schema'", [])?;
    Ok(())
}

/// Schema 8 → 9: `accounts.institution` names the bank an account lives at. It comes from
/// the source's connection list, which is not kept in `raw_json`, so rows fill on the next
/// sync. Idempotent.
fn migrate_v9(conn: &Connection) -> Result<(), Error> {
    if !has_column(conn, "accounts", "institution")? {
        conn.execute_batch("ALTER TABLE accounts ADD COLUMN institution TEXT;")?;
    }
    conn.execute("UPDATE meta SET value='9' WHERE key='schema'", [])?;
    Ok(())
}

/// Schema 9 → 10: a category can be kept out of the AI option list (`send_to_ai = 0`).
/// Existing rows stay sent. Idempotent.
fn migrate_v10(conn: &Connection) -> Result<(), Error> {
    if !has_column(conn, "categories", "send_to_ai")? {
        conn.execute_batch(
            "ALTER TABLE categories ADD COLUMN send_to_ai INTEGER NOT NULL DEFAULT 1;",
        )?;
    }
    conn.execute("UPDATE meta SET value='10' WHERE key='schema'", [])?;
    Ok(())
}

/// Schema 10 → 11: `ai_answers.probability` keeps the picked choice's probability so the
/// probability gate can judge cached answers. Rows added before it are backfilled from the
/// last recorded response, so they do not need to be asked again. Idempotent.
fn migrate_v11(conn: &Connection) -> Result<(), Error> {
    if !has_column(conn, "ai_answers", "probability")? {
        conn.execute_batch(
            "ALTER TABLE ai_answers ADD COLUMN probability REAL NOT NULL DEFAULT 0;",
        )?;
        backfill_ai_probability(conn)?;
    }
    conn.execute("UPDATE meta SET value='11' WHERE key='schema'", [])?;
    Ok(())
}

/// Fill `ai_answers.probability` from each answer's last recorded response. Rows without a
/// readable trail keep 0.
fn backfill_ai_probability(conn: &Connection) -> Result<(), Error> {
    let rows: Vec<(String, String)> = {
        let mut stmt = conn.prepare(
            "SELECT normalized_payee, exchanges FROM ai_answers
             WHERE exchanges IS NOT NULL AND error IS NULL",
        )?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        rows
    };
    for (payee, exchanges) in rows {
        let Ok(exchanges) = serde_json::from_str::<Vec<AiExchange>>(&exchanges) else {
            continue;
        };
        let Some(last) = exchanges.last() else {
            continue;
        };
        let p = pick_probability(&last.response);
        if p > 0.0 {
            conn.execute(
                "UPDATE ai_answers SET probability=?1 WHERE normalized_payee=?2",
                params![p, payee],
            )?;
        }
    }
    Ok(())
}

/// Pretty-print stored JSON; anything that is not JSON comes back as it was.
fn pretty_json(s: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(s) {
        Ok(v) => serde_json::to_string_pretty(&v).unwrap_or_else(|_| s.to_string()),
        Err(_) => s.to_string(),
    }
}

/// What the bank sent for one transaction, as stored on import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawTxnData {
    pub transaction: Option<String>,
    pub account: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub struct ImportStats {
    pub inserted: u32,
    pub updated: u32,
    pub skipped_tombstone: u32,
    pub matched_pending: u32,
}

enum ImportAction {
    Inserted,
    Updated,
    SkippedTombstone,
    MatchedPending,
}

#[derive(Debug, Clone)]
pub struct ConnectionRow {
    pub id: String,
    pub source_id: String,
    pub name: String,
    pub last_sync_at: Option<i64>,
    pub last_error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::NormalizedAccount;

    /// A ledger created before rule actions, hidden accounts, and the income flag existed.
    fn v1_schema(conn: &Connection) {
        conn.execute_batch(
            r#"
            CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
            CREATE TABLE connections (id TEXT PRIMARY KEY, source_id TEXT NOT NULL, name TEXT NOT NULL, secrets TEXT NOT NULL, created_at INTEGER NOT NULL, last_sync_at INTEGER, last_error TEXT);
            CREATE TABLE accounts (id TEXT PRIMARY KEY, connection_id TEXT NOT NULL REFERENCES connections(id), remote_id TEXT NOT NULL, name TEXT NOT NULL, currency TEXT NOT NULL, balance_cents INTEGER NOT NULL, available_cents INTEGER, balance_date INTEGER, UNIQUE(connection_id, remote_id));
            CREATE TABLE categories (id TEXT PRIMARY KEY, name TEXT NOT NULL, sort_order INTEGER NOT NULL DEFAULT 0);
            CREATE TABLE transactions (id TEXT PRIMARY KEY, account_id TEXT NOT NULL REFERENCES accounts(id), remote_id TEXT NOT NULL, posted_at INTEGER NOT NULL, transacted_at INTEGER, amount_cents INTEGER NOT NULL, description TEXT NOT NULL, pending INTEGER NOT NULL DEFAULT 0, user_payee TEXT, user_posted_at INTEGER, user_amount_cents INTEGER, notes TEXT, category_id TEXT REFERENCES categories(id), excluded INTEGER NOT NULL DEFAULT 0, deleted INTEGER NOT NULL DEFAULT 0, transfer_peer_id TEXT, transfer_account_id TEXT, parent_id TEXT, categorized_by TEXT, UNIQUE(account_id, remote_id));
            CREATE TABLE rules (id TEXT PRIMARY KEY, priority INTEGER NOT NULL, description_contains TEXT, description_regex TEXT, amount_min_cents INTEGER, amount_max_cents INTEGER, account_id TEXT, category_id TEXT NOT NULL REFERENCES categories(id), enabled INTEGER NOT NULL DEFAULT 1);
            INSERT INTO meta (key, value) VALUES ('schema', '1');
            INSERT INTO categories (id, name) VALUES ('c1', 'Food');
            INSERT INTO rules (id, priority, description_contains, category_id) VALUES ('r1', 1, 'costco', 'c1');
            "#,
        )
        .unwrap();
    }

    #[test]
    fn migrate_v1_ledger_keeps_rules_and_adds_columns() {
        let conn = Connection::open_in_memory().unwrap();
        v1_schema(&conn);
        migrate(&conn).unwrap();
        migrate(&conn).unwrap(); // idempotent

        assert!(has_column(&conn, "accounts", "hidden").unwrap());
        assert!(has_column(&conn, "transactions", "is_income").unwrap());
        assert!(has_column(&conn, "transactions", "transfer_kind").unwrap());
        assert!(has_column(&conn, "categories", "description").unwrap());
        conn.execute(
            "INSERT INTO ai_answers (normalized_payee, category_id, confidence, provider, asked_at)
             VALUES ('costco', NULL, 0.3, 'typesafe', 1)",
            [],
        )
        .unwrap();
        assert!(has_column(&conn, "rules", "action").unwrap());
        assert!(has_column(&conn, "rules", "description_pattern").unwrap());
        assert!(!has_column(&conn, "rules", "description_contains").unwrap());
        let (cat, action, pattern): (Option<String>, String, String) = conn
            .query_row(
                "SELECT category_id, action, description_pattern FROM rules WHERE id='r1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(cat.as_deref(), Some("c1"));
        assert_eq!(action, "category");
        // The old "contains costco" phrase still matches the same rows as a pattern.
        assert_eq!(pattern, "*costco*");
        // category_id is nullable now, so flag rules can be stored.
        conn.execute(
            "INSERT INTO rules (id, priority, description_pattern, action) VALUES ('r2', 2, 'payroll', 'income')",
            [],
        )
        .unwrap();
        let schema: String = conn
            .query_row("SELECT value FROM meta WHERE key='schema'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(has_column(&conn, "accounts", "raw_json").unwrap());
        assert!(has_column(&conn, "transactions", "raw_json").unwrap());
        assert!(has_column(&conn, "ai_answers", "exchanges").unwrap());
        assert!(has_column(&conn, "transactions", "ai_failed_at").unwrap());
        assert!(has_column(&conn, "ai_answers", "error").unwrap());
        assert!(has_column(&conn, "categories", "parent_id").unwrap());
        assert!(has_column(&conn, "categories", "in_budget").unwrap());
        // Old categories stay top-level and in budget; a child can point at one of them.
        let (parent, in_budget): (Option<String>, i64) = conn
            .query_row(
                "SELECT parent_id, in_budget FROM categories WHERE id='c1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(parent, None);
        assert_eq!(in_budget, 1);
        conn.execute(
            "INSERT INTO categories (id, name, parent_id, in_budget) VALUES ('c2', 'Fees', 'c1', 0)",
            [],
        )
        .unwrap();
        assert!(has_column(&conn, "accounts", "institution").unwrap());
        assert!(has_column(&conn, "categories", "send_to_ai").unwrap());
        let send_to_ai: i64 = conn
            .query_row("SELECT send_to_ai FROM categories WHERE id='c1'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(send_to_ai, 1);
        assert_eq!(schema, "11");
    }

    fn one_txn_set(remote_id: &str, raw: Option<&str>, acc_raw: Option<&str>) -> AccountSet {
        AccountSet {
            errors: vec![],
            accounts: vec![NormalizedAccount {
                remote_id: "acct".into(),
                conn_id: "c".into(),
                name: "Checking".into(),
                institution: Some("Example Bank".into()),
                currency: "USD".into(),
                balance_cents: 0,
                available_cents: None,
                balance_date: 1_700_000_000,
                transactions: vec![NormalizedTxn {
                    remote_id: remote_id.into(),
                    posted: 1_700_000_100,
                    transacted_at: None,
                    amount_cents: -500,
                    description: "Coffee".into(),
                    pending: false,
                    raw: raw.map(String::from),
                }],
                raw: acc_raw.map(String::from),
            }],
        }
    }

    #[test]
    fn replacing_secrets_keeps_history_and_adds_new_accounts() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), "pass").unwrap();
        let cid = store
            .add_connection("simplefin", "Demo", &ConnectionSecrets { inner: "old".into() })
            .unwrap();
        store
            .upsert_imported(&cid, &one_txn_set("t1", None, None))
            .unwrap();
        let before = store.list_transactions(false, None).unwrap()[0].id.clone();

        store
            .replace_connection_secrets(&cid, &ConnectionSecrets { inner: "new".into() })
            .unwrap();
        assert_eq!(store.connection_secrets(&cid).unwrap().inner, "new");

        // The next sync sees the same account plus a new card; nothing is duplicated.
        let mut set = one_txn_set("t1", None, None);
        let mut card = set.accounts[0].clone();
        card.remote_id = "new-card".into();
        card.name = "Travel (1234)".into();
        card.transactions[0].remote_id = "t2".into();
        set.accounts.push(card);
        store.upsert_imported(&cid, &set).unwrap();

        let txns = store.list_transactions(false, None).unwrap();
        assert_eq!(txns.len(), 2);
        assert!(txns.iter().any(|t| t.id == before));
        assert_eq!(store.list_accounts().unwrap().len(), 2);
        assert_eq!(store.list_connections().unwrap().len(), 1);
    }

    #[test]
    fn replacing_secrets_on_missing_connection_errors() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), "pass").unwrap();
        let err = store
            .replace_connection_secrets("nope", &ConnectionSecrets { inner: "x".into() })
            .unwrap_err();
        assert_eq!(err.as_user_message(), "That connection is gone.");
    }

    #[test]
    fn raw_json_is_stored_refreshed_and_pretty_printed() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), "pass").unwrap();
        let cid = store
            .add_connection(
                "simplefin",
                "Demo",
                &ConnectionSecrets { inner: "x".into() },
            )
            .unwrap();

        // Imported before raw data was kept: both parts are missing.
        store
            .upsert_imported(&cid, &one_txn_set("t1", None, None))
            .unwrap();
        let id = store.list_transactions(false, None).unwrap()[0].id.clone();
        let raw = store.raw_transaction(&id).unwrap().unwrap();
        assert_eq!(
            raw,
            RawTxnData {
                transaction: None,
                account: None
            }
        );

        // The next sync fills them in and re-syncs replace them.
        store
            .upsert_imported(
                &cid,
                &one_txn_set(
                    "t1",
                    Some(r#"{"id":"t1","extra":{"a":1}}"#),
                    Some(r#"{"id":"acct"}"#),
                ),
            )
            .unwrap();
        let raw = store.raw_transaction(&id).unwrap().unwrap();
        assert_eq!(
            raw.transaction.as_deref(),
            Some("{\n  \"extra\": {\n    \"a\": 1\n  },\n  \"id\": \"t1\"\n}")
        );
        assert_eq!(raw.account.as_deref(), Some("{\n  \"id\": \"acct\"\n}"));

        // A split line shows its parent's raw copy.
        let cat = store.add_category("Food").unwrap();
        store
            .split_transaction(&id, &[(Some(cat.clone()), -200), (Some(cat), -300)])
            .unwrap();
        let child: String = store
            .conn()
            .query_row(
                "SELECT id FROM transactions WHERE parent_id=?1 LIMIT 1",
                params![id],
                |r| r.get(0),
            )
            .unwrap();
        let child_raw = store.raw_transaction(&child).unwrap().unwrap();
        assert_eq!(child_raw.transaction, raw.transaction);

        assert!(store.raw_transaction("nope").unwrap().is_none());
    }

    #[test]
    fn change_passphrase_reencrypts_and_rejects_the_old_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let salt_of = |blob: &[u8]| {
            let mut salt = [0u8; 16];
            salt.copy_from_slice(&blob[5..21]);
            salt
        };
        {
            let mut store = Store::open(&path, "old-pass").unwrap();
            store.add_category("Food").unwrap();
            let before = fs::read(path.join(LEDGER_FILE)).unwrap();

            let err = store.change_passphrase("nope", "new-pass").unwrap_err();
            assert_eq!(err.as_user_message(), "Current passphrase is wrong.");
            let err = store.change_passphrase("old-pass", "").unwrap_err();
            assert_eq!(err.as_user_message(), "Enter a new passphrase.");
            let err = store.change_passphrase("old-pass", "old-pass").unwrap_err();
            assert_eq!(
                err.as_user_message(),
                "New passphrase is the same as the current one."
            );
            // A rejected change must not rewrite the file.
            assert_eq!(fs::read(path.join(LEDGER_FILE)).unwrap(), before);

            assert!(!path.join(LEDGER_BACKUP).exists());

            store.change_passphrase("old-pass", "new-pass").unwrap();
            let after = fs::read(path.join(LEDGER_FILE)).unwrap();
            assert_ne!(salt_of(&before), salt_of(&after));
            let backup = fs::read(path.join(LEDGER_BACKUP)).unwrap();
            let old = crypto::decrypt("old-pass", &backup).unwrap();
            assert!(old.plaintext.windows(4).any(|w| w == b"Food"));
            assert!(crypto::decrypt("old-pass", &after).is_err());
            assert!(crypto::decrypt("new-pass", &backup).is_err());
        }
        // Locking rewrites ledger.enc with the new passphrase and must leave the backup.
        let backup_after_close = fs::read(path.join(LEDGER_BACKUP)).unwrap();
        assert!(crypto::decrypt("old-pass", &backup_after_close).is_ok());
        assert!(Store::open(&path, "old-pass").is_err());
        assert!(path.join(LEDGER_BACKUP).exists());
        let store = Store::open(&path, "new-pass").unwrap();
        assert!(!path.join(LEDGER_BACKUP).exists());
        let names: Vec<_> = store
            .list_categories()
            .unwrap()
            .into_iter()
            .map(|c| c.name)
            .collect();
        assert_eq!(names, vec!["Food".to_string()]);
    }

    #[test]
    fn debug_flag_defaults_off_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), "pass").unwrap();
        assert!(!store.debug_enabled().unwrap());
        store.set_debug_enabled(true).unwrap();
        assert!(store.debug_enabled().unwrap());
        store.set_debug_enabled(false).unwrap();
        assert!(!store.debug_enabled().unwrap());
    }

    #[test]
    fn status_timeout_defaults_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), "pass").unwrap();
        assert_eq!(
            store.status_timeout_secs().unwrap(),
            DEFAULT_STATUS_TIMEOUT_SECS
        );
        store.set_status_timeout_secs(12).unwrap();
        assert_eq!(store.status_timeout_secs().unwrap(), 12);
        assert!(store.set_status_timeout_secs(0).is_err());
        assert!(store.set_status_timeout_secs(121).is_err());
        assert_eq!(store.status_timeout_secs().unwrap(), 12);
        // Garbage in meta falls back to the default instead of failing.
        store
            .conn
            .execute(
                "UPDATE meta SET value='abc' WHERE key='status_timeout_secs'",
                [],
            )
            .unwrap();
        assert_eq!(
            store.status_timeout_secs().unwrap(),
            DEFAULT_STATUS_TIMEOUT_SECS
        );
    }

    #[test]
    fn theme_defaults_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), "pass").unwrap();
        assert_eq!(store.theme().unwrap(), DEFAULT_THEME);
        for id in ["ink", "paper", "newsprint", "ledger"] {
            store.set_theme(id).unwrap();
            assert_eq!(store.theme().unwrap(), id);
        }
        assert!(store.set_theme("nope").is_err());
        assert_eq!(store.theme().unwrap(), "ledger");
        // Garbage or a blank value falls back to Ledger instead of failing.
        store
            .conn
            .execute("UPDATE meta SET value='abc' WHERE key='theme'", [])
            .unwrap();
        assert_eq!(store.theme().unwrap(), DEFAULT_THEME);
        store
            .conn
            .execute("UPDATE meta SET value='' WHERE key='theme'", [])
            .unwrap();
        assert_eq!(store.theme().unwrap(), DEFAULT_THEME);
    }

    #[test]
    fn open_screen_and_activity_scope_default_and_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), "pass").unwrap();
        assert_eq!(store.open_screen().unwrap(), DEFAULT_OPEN_SCREEN);
        assert_eq!(store.activity_scope().unwrap(), DEFAULT_ACTIVITY_SCOPE);
        store.set_open_screen("activity").unwrap();
        store.set_activity_scope("uncategorized").unwrap();
        assert_eq!(store.open_screen().unwrap(), "activity");
        assert_eq!(store.activity_scope().unwrap(), "uncategorized");
        store.set_open_screen("categories").unwrap();
        store.set_activity_scope("ai").unwrap();
        assert_eq!(store.open_screen().unwrap(), "categories");
        assert_eq!(store.activity_scope().unwrap(), "ai");
        store.set_activity_scope("excluded").unwrap();
        assert_eq!(store.activity_scope().unwrap(), "excluded");
        store.set_open_screen("month").unwrap();
        store.set_activity_scope("all").unwrap();
        assert!(store.set_open_screen("setup").is_err());
        assert!(store.set_activity_scope("pending").is_err());
        assert_eq!(store.open_screen().unwrap(), "month");
        assert_eq!(store.activity_scope().unwrap(), "all");
        store
            .conn
            .execute("UPDATE meta SET value='nope' WHERE key='open_screen'", [])
            .unwrap();
        store
            .conn
            .execute("UPDATE meta SET value='' WHERE key='activity_scope'", [])
            .unwrap();
        assert_eq!(store.open_screen().unwrap(), DEFAULT_OPEN_SCREEN);
        assert_eq!(store.activity_scope().unwrap(), DEFAULT_ACTIVITY_SCOPE);
    }

    #[test]
    fn ai_settings_roundtrip_with_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), "pass").unwrap();
        let s = store.ai_settings().unwrap();
        assert!(s.provider.is_none());
        assert!(s.api_key.is_empty());
        assert!((s.threshold - 0.70).abs() < 1e-9);
        assert!(s.use_confidence);
        assert!(!s.use_probability);
        assert!((s.probability_threshold - 0.30).abs() < 1e-9);
        assert_eq!(s.combine, ScoreCombine::Any);
        assert!(!s.after_sync);
        assert!(s.endpoint.is_none());
        assert!(s.ca_cert.is_none());
        assert!(s.model.is_none());
        assert!(!s.is_configured());

        store
            .set_ai_settings(&AiSettings {
                provider: Some("typesafe".into()),
                api_key: AiSecret(" sk-1 ".into()),
                endpoint: Some(" https://laya.home:8321 ".into()),
                ca_cert: Some("-----BEGIN CERTIFICATE-----\nabc\n-----END CERTIFICATE-----".into()),
                model: Some(" winnow:e4b ".into()),
                use_confidence: false,
                threshold: 1.5,
                use_probability: true,
                probability_threshold: -0.2,
                combine: ScoreCombine::All,
                after_sync: true,
            })
            .unwrap();
        let s = store.ai_settings().unwrap();
        assert!(!s.use_confidence);
        assert!(s.use_probability);
        assert_eq!(s.probability_threshold, 0.0);
        assert_eq!(s.combine, ScoreCombine::All);
        assert_eq!(s.provider.as_deref(), Some("typesafe"));
        assert_eq!(s.api_key.0, "sk-1");
        assert_eq!(s.endpoint.as_deref(), Some("https://laya.home:8321"));
        assert!(s.ca_cert.as_deref().unwrap().starts_with("-----BEGIN"));
        assert_eq!(s.model.as_deref(), Some("winnow:e4b"));
        assert!((s.threshold - 1.0).abs() < 1e-9);
        assert!(s.after_sync);
        assert!(s.is_configured());

        // Blank endpoint, certificate, and model read back as None.
        store
            .set_ai_settings(&AiSettings {
                endpoint: Some("  ".into()),
                ca_cert: None,
                model: Some(" ".into()),
                ..s.clone()
            })
            .unwrap();
        let s = store.ai_settings().unwrap();
        assert!(s.endpoint.is_none());
        assert!(s.ca_cert.is_none());
        assert!(s.model.is_none());

        // Clearing the provider turns the feature off again.
        store
            .set_ai_settings(&AiSettings {
                provider: None,
                ..s
            })
            .unwrap();
        assert!(!store.ai_settings().unwrap().is_configured());
    }

    #[test]
    fn migrate_v11_backfills_probability_from_the_trail() {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        // Pretend these rows predate the column.
        conn.execute_batch("ALTER TABLE ai_answers DROP COLUMN probability;")
            .unwrap();
        let trail = serde_json::to_string(&vec![AiExchange {
            method: "POST".into(),
            url: "https://x".into(),
            request: "{}".into(),
            status: Some(200),
            response: r#"{"answers":{"category":{"choice":"Shopping","probabilities":{"Shopping":0.35,"other":0.2},"confidence":0.4}}}"#.into(),
        }])
        .unwrap();
        conn.execute(
            "INSERT INTO ai_answers (normalized_payee, category_id, confidence, provider, asked_at, exchanges)
             VALUES ('target', 'c1', 0.4, 'typesafe', 1, ?1), ('old', NULL, 0.3, 'typesafe', 1, NULL)",
            [trail],
        )
        .unwrap();
        migrate(&conn).unwrap();
        let p = |payee: &str| -> f64 {
            conn.query_row(
                "SELECT probability FROM ai_answers WHERE normalized_payee=?1",
                [payee],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert!((p("target") - 0.35).abs() < 1e-9);
        assert_eq!(p("old"), 0.0);
        let schema: String = conn
            .query_row("SELECT value FROM meta WHERE key='schema'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(schema, "11");
    }

    #[test]
    fn ai_settings_reads_legacy_laya_id_as_lmr() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), "pass").unwrap();
        store
            .set_ai_settings(&AiSettings {
                provider: Some(LEGACY_LMR_ID.into()),
                ..Default::default()
            })
            .unwrap();
        let s = store.ai_settings().unwrap();
        assert_eq!(s.provider.as_deref(), Some("lmr"));
        assert!(s.is_configured());
    }
}
