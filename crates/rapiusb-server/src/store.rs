use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use rapiusb_core::{AuditEvent, ClientRecord, ClientStatus, DevicePolicy, DevicePolicyPatch};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub fn random_hex(num_bytes: usize) -> String {
    let mut out = vec![0u8; num_bytes];
    for b in &mut out {
        *b = rand::random::<u8>();
    }
    hex::encode(out)
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn write_secret_file(path: &Path, secret: &str) -> Result<(), String> {
    fs::write(path, format!("{secret}\n")).map_err(|e| format!("secret write failed: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("chmod 0600 failed: {e}"))?;
    }
    Ok(())
}

fn read_or_create_secret(
    path: &Path,
    override_val: Option<&str>,
    num_bytes: usize,
) -> Result<String, String> {
    if let Some(v) = override_val.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(v.to_owned());
    }
    if path.exists() {
        let existing = fs::read_to_string(path)
            .map_err(|e| format!("secret read failed: {e}"))?
            .trim()
            .to_owned();
        if !existing.is_empty() {
            return Ok(existing);
        }
    }
    let generated = random_hex(num_bytes);
    write_secret_file(path, &generated)?;
    Ok(generated)
}

#[derive(Debug, Clone)]
pub struct BootstrapSecrets {
    pub server_id: String,
    pub admin_token_file: std::path::PathBuf,
    pub pairing_code_file: std::path::PathBuf,
}

pub struct SqliteStore {
    conn: Mutex<Connection>,
    server_id: String,
}

impl SqliteStore {
    pub fn open(
        data_dir: &Path,
        admin_token_override: Option<&str>,
        pairing_code_override: Option<&str>,
        default_server_name: &str,
    ) -> Result<(Self, BootstrapSecrets), String> {
        fs::create_dir_all(data_dir).map_err(|e| format!("create data_dir failed: {e}"))?;
        let db_path = data_dir.join("rapiusb.db");
        let conn = Connection::open(&db_path).map_err(|e| format!("sqlite open failed: {e}"))?;

        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS kv_settings (
                 key TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS device_policies (
                 policy_key TEXT PRIMARY KEY,
                 alias TEXT,
                 allowed INTEGER NOT NULL DEFAULT 1,
                 allowed_clients_json TEXT NOT NULL DEFAULT '[]',
                 updated_at_ms INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS clients (
                 client_id TEXT PRIMARY KEY,
                 client_name TEXT NOT NULL,
                 token_sha256 TEXT NOT NULL UNIQUE,
                 status TEXT NOT NULL,
                 created_at_ms INTEGER NOT NULL,
                 last_seen_ms INTEGER
             );
             CREATE TABLE IF NOT EXISTS audit_events (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 ts_ms INTEGER NOT NULL,
                 level TEXT NOT NULL,
                 kind TEXT NOT NULL,
                 device_id TEXT,
                 bus_id TEXT,
                 client_id TEXT,
                 message TEXT NOT NULL,
                 detail_json TEXT
             );",
        )
        .map_err(|e| format!("sqlite schema init failed: {e}"))?;

        let server_id = match conn
            .query_row(
                "SELECT value FROM kv_settings WHERE key = 'server_id'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| e.to_string())?
        {
            Some(id) => id,
            None => {
                let id = format!("srv_{}", random_hex(8));
                conn.execute(
                    "INSERT INTO kv_settings (key, value) VALUES ('server_id', ?1)",
                    params![id],
                )
                .map_err(|e| e.to_string())?;
                id
            }
        };

        conn.execute(
            "INSERT OR IGNORE INTO kv_settings (key, value) VALUES ('server_name', ?1)",
            params![default_server_name],
        )
        .map_err(|e| e.to_string())?;

        let admin_token_file = data_dir.join("admin.token");
        let admin_token = read_or_create_secret(&admin_token_file, admin_token_override, 32)?;
        let admin_hash = sha256_hex(admin_token.as_bytes());
        conn.execute(
            "INSERT INTO kv_settings (key, value) VALUES ('admin_token_sha256', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![admin_hash],
        )
        .map_err(|e| e.to_string())?;

        let pairing_code_file = data_dir.join("pairing.code");
        let pairing_code = read_or_create_secret(&pairing_code_file, pairing_code_override, 6)?;
        let pairing_hash = sha256_hex(pairing_code.as_bytes());
        conn.execute(
            "INSERT INTO kv_settings (key, value) VALUES ('pairing_code_sha256', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![pairing_hash],
        )
        .map_err(|e| e.to_string())?;

        Ok((
            Self {
                conn: Mutex::new(conn),
                server_id: server_id.clone(),
            },
            BootstrapSecrets {
                server_id,
                admin_token_file,
                pairing_code_file,
            },
        ))
    }

    pub fn server_id(&self) -> &str {
        &self.server_id
    }

    pub fn server_name(&self) -> Result<String, String> {
        let conn = self.conn.lock().map_err(|_| "sqlite lock poisoned")?;
        conn.query_row(
            "SELECT value FROM kv_settings WHERE key = 'server_name'",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())
    }

    pub fn set_server_name(&self, name: &str) -> Result<(), String> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err("server_name cannot be empty".into());
        }
        let conn = self.conn.lock().map_err(|_| "sqlite lock poisoned")?;
        conn.execute(
            "INSERT INTO kv_settings (key, value) VALUES ('server_name', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![trimmed],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn verify_admin_token(&self, candidate: &str) -> Result<bool, String> {
        let candidate_hash = sha256_hex(candidate.trim().as_bytes());
        let conn = self.conn.lock().map_err(|_| "sqlite lock poisoned")?;
        let stored: String = conn
            .query_row(
                "SELECT value FROM kv_settings WHERE key = 'admin_token_sha256'",
                [],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        Ok(constant_time_eq(
            stored.as_bytes(),
            candidate_hash.as_bytes(),
        ))
    }

    pub fn verify_pairing_code(&self, candidate: &str) -> Result<bool, String> {
        let candidate_hash = sha256_hex(candidate.trim().as_bytes());
        let conn = self.conn.lock().map_err(|_| "sqlite lock poisoned")?;
        let stored: String = conn
            .query_row(
                "SELECT value FROM kv_settings WHERE key = 'pairing_code_sha256'",
                [],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        Ok(constant_time_eq(
            stored.as_bytes(),
            candidate_hash.as_bytes(),
        ))
    }

    pub fn authenticate_client_token(
        &self,
        candidate: &str,
    ) -> Result<Option<ClientRecord>, String> {
        let token_hash = sha256_hex(candidate.trim().as_bytes());
        let now = now_ms();
        let conn = self.conn.lock().map_err(|_| "sqlite lock poisoned")?;
        let found = conn
            .query_row(
                "SELECT client_id, client_name, status, created_at_ms, last_seen_ms
                 FROM clients WHERE token_sha256 = ?1",
                params![token_hash],
                |row| {
                    let status_str: String = row.get(2)?;
                    Ok(ClientRecord {
                        client_id: row.get(0)?,
                        client_name: row.get(1)?,
                        status: ClientStatus::parse(&status_str).unwrap_or(ClientStatus::Revoked),
                        created_at_ms: row.get(3)?,
                        last_seen_ms: row.get(4)?,
                    })
                },
            )
            .optional()
            .map_err(|e| e.to_string())?;

        if let Some(mut rec) = found {
            conn.execute(
                "UPDATE clients SET last_seen_ms = ?1 WHERE client_id = ?2",
                params![now, rec.client_id],
            )
            .map_err(|e| e.to_string())?;
            rec.last_seen_ms = Some(now);
            Ok(Some(rec))
        } else {
            Ok(None)
        }
    }

    pub fn register_client(
        &self,
        client_name: &str,
        status: ClientStatus,
    ) -> Result<(ClientRecord, String), String> {
        let trimmed = client_name.trim();
        if trimmed.is_empty() {
            return Err("client_name cannot be empty".into());
        }
        let client_id = format!("cli_{}", random_hex(8));
        let raw_token = format!("rapi_cli_{}", random_hex(24));
        let token_hash = sha256_hex(raw_token.as_bytes());
        let created_at_ms = now_ms();

        let conn = self.conn.lock().map_err(|_| "sqlite lock poisoned")?;
        conn.execute(
            "INSERT INTO clients (client_id, client_name, token_sha256, status, created_at_ms, last_seen_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![client_id, trimmed, token_hash, status.as_str(), created_at_ms],
        )
        .map_err(|e| e.to_string())?;

        Ok((
            ClientRecord {
                client_id,
                client_name: trimmed.to_owned(),
                status,
                created_at_ms,
                last_seen_ms: Some(created_at_ms),
            },
            raw_token,
        ))
    }

    pub fn list_clients(&self) -> Result<Vec<ClientRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "sqlite lock poisoned")?;
        let mut stmt = conn
            .prepare(
                "SELECT client_id, client_name, status, created_at_ms, last_seen_ms
                 FROM clients ORDER BY created_at_ms DESC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                let st: String = row.get(2)?;
                Ok(ClientRecord {
                    client_id: row.get(0)?,
                    client_name: row.get(1)?,
                    status: ClientStatus::parse(&st).unwrap_or(ClientStatus::Revoked),
                    created_at_ms: row.get(3)?,
                    last_seen_ms: row.get(4)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    pub fn update_client_status(
        &self,
        client_id: &str,
        status: ClientStatus,
    ) -> Result<Option<ClientRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "sqlite lock poisoned")?;
        let changed = conn
            .execute(
                "UPDATE clients SET status = ?1 WHERE client_id = ?2",
                params![status.as_str(), client_id],
            )
            .map_err(|e| e.to_string())?;
        if changed == 0 {
            return Ok(None);
        }
        conn.query_row(
            "SELECT client_id, client_name, status, created_at_ms, last_seen_ms
             FROM clients WHERE client_id = ?1",
            params![client_id],
            |row| {
                let st: String = row.get(2)?;
                Ok(ClientRecord {
                    client_id: row.get(0)?,
                    client_name: row.get(1)?,
                    status: ClientStatus::parse(&st).unwrap_or(ClientStatus::Revoked),
                    created_at_ms: row.get(3)?,
                    last_seen_ms: row.get(4)?,
                })
            },
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn delete_client(&self, client_id: &str) -> Result<bool, String> {
        let conn = self.conn.lock().map_err(|_| "sqlite lock poisoned")?;
        let deleted = conn
            .execute(
                "DELETE FROM clients WHERE client_id = ?1",
                params![client_id],
            )
            .map_err(|e| e.to_string())?;
        Ok(deleted > 0)
    }

    pub fn get_policy(&self, policy_key: &str) -> Result<DevicePolicy, String> {
        let conn = self.conn.lock().map_err(|_| "sqlite lock poisoned")?;
        let found = conn
            .query_row(
                "SELECT policy_key, alias, allowed, allowed_clients_json, updated_at_ms
                 FROM device_policies WHERE policy_key = ?1",
                params![policy_key],
                |row| {
                    let allowed_int: i64 = row.get(2)?;
                    let clients_json: String = row.get(3)?;
                    let allowed_client_ids: Vec<String> =
                        serde_json::from_str(&clients_json).unwrap_or_default();
                    Ok(DevicePolicy {
                        policy_key: row.get(0)?,
                        alias: row.get(1)?,
                        allowed: allowed_int != 0,
                        allowed_client_ids,
                        updated_at_ms: row.get(4)?,
                    })
                },
            )
            .optional()
            .map_err(|e| e.to_string())?;
        Ok(found.unwrap_or_else(|| DevicePolicy::default_for(policy_key)))
    }

    pub fn list_policies(&self) -> Result<BTreeMap<String, DevicePolicy>, String> {
        let conn = self.conn.lock().map_err(|_| "sqlite lock poisoned")?;
        let mut stmt = conn
            .prepare(
                "SELECT policy_key, alias, allowed, allowed_clients_json, updated_at_ms
                 FROM device_policies",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                let allowed_int: i64 = row.get(2)?;
                let clients_json: String = row.get(3)?;
                let allowed_client_ids: Vec<String> =
                    serde_json::from_str(&clients_json).unwrap_or_default();
                Ok(DevicePolicy {
                    policy_key: row.get(0)?,
                    alias: row.get(1)?,
                    allowed: allowed_int != 0,
                    allowed_client_ids,
                    updated_at_ms: row.get(4)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut map = BTreeMap::new();
        for item in rows {
            let p = item.map_err(|e| e.to_string())?;
            map.insert(p.policy_key.clone(), p);
        }
        Ok(map)
    }

    pub fn upsert_policy(
        &self,
        policy_key: &str,
        patch: &DevicePolicyPatch,
    ) -> Result<DevicePolicy, String> {
        let mut current = self.get_policy(policy_key)?;
        if let Some(alias) = &patch.alias {
            let trimmed = alias.trim();
            current.alias = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            };
        }
        if let Some(allowed) = patch.allowed {
            current.allowed = allowed;
        }
        if let Some(clients) = &patch.allowed_client_ids {
            current.allowed_client_ids = clients.clone();
        }
        current.updated_at_ms = now_ms();
        let clients_json =
            serde_json::to_string(&current.allowed_client_ids).map_err(|e| e.to_string())?;

        let conn = self.conn.lock().map_err(|_| "sqlite lock poisoned")?;
        conn.execute(
            "INSERT INTO device_policies (policy_key, alias, allowed, allowed_clients_json, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(policy_key) DO UPDATE SET
                 alias = excluded.alias,
                 allowed = excluded.allowed,
                 allowed_clients_json = excluded.allowed_clients_json,
                 updated_at_ms = excluded.updated_at_ms",
            params![
                current.policy_key,
                current.alias,
                i64::from(current.allowed),
                clients_json,
                current.updated_at_ms
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(current)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn append_audit(
        &self,
        level: &str,
        kind: &str,
        device_id: Option<&str>,
        bus_id: Option<&str>,
        client_id: Option<&str>,
        message: &str,
        detail_json: Option<&str>,
    ) -> Result<AuditEvent, String> {
        let ts_ms = now_ms();
        let conn = self.conn.lock().map_err(|_| "sqlite lock poisoned")?;
        conn.execute(
            "INSERT INTO audit_events (ts_ms, level, kind, device_id, bus_id, client_id, message, detail_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![ts_ms, level, kind, device_id, bus_id, client_id, message, detail_json],
        )
        .map_err(|e| e.to_string())?;
        let id = conn.last_insert_rowid();
        if id > 10_050 {
            let _ = conn.execute(
                "DELETE FROM audit_events WHERE id <= ?1",
                params![id - 10_000],
            );
        }
        Ok(AuditEvent {
            id,
            ts_ms,
            level: level.to_owned(),
            kind: kind.to_owned(),
            device_id: device_id.map(str::to_owned),
            bus_id: bus_id.map(str::to_owned),
            client_id: client_id.map(str::to_owned),
            message: message.to_owned(),
            detail_json: detail_json.map(str::to_owned),
        })
    }

    pub fn query_audits(
        &self,
        limit: usize,
        kind: Option<&str>,
        query: Option<&str>,
    ) -> Result<Vec<AuditEvent>, String> {
        let capped = limit.clamp(1, 2000) as i64;
        let kind_filter = kind.map(str::trim).filter(|s| !s.is_empty());
        let text_filter = query
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|q| format!("%{}%", q.to_lowercase()));

        let conn = self.conn.lock().map_err(|_| "sqlite lock poisoned")?;
        let mut stmt = conn
            .prepare(
                "SELECT id, ts_ms, level, kind, device_id, bus_id, client_id, message, detail_json
                 FROM audit_events
                 WHERE (?1 IS NULL OR kind = ?1)
                   AND (?2 IS NULL OR lower(message) LIKE ?2 OR lower(COALESCE(bus_id, '')) LIKE ?2 OR lower(COALESCE(client_id, '')) LIKE ?2)
                 ORDER BY id DESC
                 LIMIT ?3",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![kind_filter, text_filter, capped], |row| {
                Ok(AuditEvent {
                    id: row.get(0)?,
                    ts_ms: row.get(1)?,
                    level: row.get(2)?,
                    kind: row.get(3)?,
                    device_id: row.get(4)?,
                    bus_id: row.get(5)?,
                    client_id: row.get(6)?,
                    message: row.get(7)?,
                    detail_json: row.get(8)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }
}
