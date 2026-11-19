use super::{Database, insert_download_on};
use crate::browser_handoff::{
    BrowserDownloadOptions, HandoffPayload, HandoffReceipt, HandoffState,
};
use common::download::Download;
use rusqlite::{Connection, OptionalExtension, Result, Row, params, types::Type};

pub struct StoredHandoff {
    pub receipt: HandoffReceipt,
    pub hash: Vec<u8>,
    pub payload: Option<HandoffPayload>,
}

impl Database {
    pub fn get_browser_handoff(&self, id: &str) -> Result<Option<StoredHandoff>> {
        handoff_on(&self.conn.lock().unwrap(), id)
    }

    pub fn stage_browser_handoff(
        &self,
        id: &str,
        hash: &[u8],
        payload: &HandoffPayload,
    ) -> Result<HandoffReceipt> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO browser_handoffs (id, request_hash, queue_id, state, payload)
             VALUES (?1, ?2, ?3, 'staged', ?4)",
            params![id, hash, payload.queue_id, encode(payload)?],
        )?;
        Ok(HandoffReceipt {
            id: id.into(),
            state: HandoffState::Staged,
            download_id: None,
        })
    }

    pub fn commit_browser_handoff(
        &self,
        id: &str,
        download: &Download,
        options: &BrowserDownloadOptions,
    ) -> Result<HandoffReceipt> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let download_id = insert_download_on(&tx, download)?;
        let session = options.session.as_ref().map(encode).transpose()?;
        tx.execute(
            "INSERT INTO browser_download_options (download_id, filename, session, relay_token)
             VALUES (?1, ?2, ?3, ?4)",
            params![download_id, options.filename, session, options.relay_token],
        )?;
        let changed = tx.execute(
            "UPDATE browser_handoffs SET state = 'committed', payload = NULL, download_id = ?2
             WHERE id = ?1 AND state = 'staged'",
            params![id, download_id],
        )?;
        if changed != 1 {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        tx.commit()?;
        Ok(HandoffReceipt {
            id: id.into(),
            state: HandoffState::Committed,
            download_id: Some(download_id),
        })
    }

    pub fn abort_browser_handoff(&self, id: &str) -> Result<HandoffReceipt> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE browser_handoffs SET state = 'aborted', payload = NULL
             WHERE id = ?1 AND state = 'staged'",
            [id],
        )?;
        Ok(HandoffReceipt {
            id: id.into(),
            state: HandoffState::Aborted,
            download_id: None,
        })
    }

    pub fn has_browser_session(&self, id: i64) -> Result<bool> {
        self.conn.lock().unwrap().query_row(
            "SELECT EXISTS(SELECT 1 FROM browser_download_options WHERE download_id = ?1 AND session IS NOT NULL)",
            [id],
            |row| row.get(0),
        )
    }

    pub fn get_browser_download_options(&self, id: i64) -> Result<Option<BrowserDownloadOptions>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT filename, session, relay_token
             FROM browser_download_options WHERE download_id = ?1",
            [id],
            |row| {
                Ok(BrowserDownloadOptions {
                    filename: row.get(0)?,
                    session: optional_json(row, 1)?,
                    relay_token: row.get(2)?,
                })
            },
        )
        .optional()
    }
}

fn handoff_on(conn: &Connection, id: &str) -> Result<Option<StoredHandoff>> {
    conn.query_row(
        "SELECT id, state, download_id, request_hash, payload
         FROM browser_handoffs WHERE id = ?1",
        [id],
        |row| {
            let state = match row.get_ref(1)?.as_str()? {
                "staged" => HandoffState::Staged,
                "committed" => HandoffState::Committed,
                "aborted" => HandoffState::Aborted,
                _ => return Err(rusqlite::Error::InvalidQuery),
            };
            Ok(StoredHandoff {
                receipt: HandoffReceipt {
                    id: row.get(0)?,
                    state,
                    download_id: row.get(2)?,
                },
                hash: row.get(3)?,
                payload: optional_json(row, 4)?,
            })
        },
    )
    .optional()
}

fn encode<T: serde::Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
}

fn optional_json<T: serde::de::DeserializeOwned>(row: &Row<'_>, index: usize) -> Result<Option<T>> {
    row.get::<_, Option<String>>(index)?
        .map(|json| {
            serde_json::from_str(&json).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(index, Type::Text, Box::new(error))
            })
        })
        .transpose()
}
