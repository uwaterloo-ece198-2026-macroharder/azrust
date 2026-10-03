use crate::protocol::FramesPacket;
use sqlx::PgPool;

pub struct StoredSummary {
    pub rows_inserted: u64,
    pub max_seq: Option<i64>,
}

fn proto_err(msg: String) -> sqlx::Error {
    sqlx::Error::Protocol(msg)
}

/// Store one packet: one row per present section, single transaction,
/// `ON CONFLICT DO NOTHING` on (device_id, boot_id, seq, type).
/// Frame-level `battery` rides on the activity row (or the lone location row).
pub async fn store_packet(
    pool: &PgPool,
    device_id: i64,
    participant_id: Option<i64>,
    session_id: Option<i64>,
    packet: &FramesPacket,
) -> Result<StoredSummary, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let mut rows_inserted = 0u64;
    let mut max_seq: Option<i64> = None;
    for f in &packet.frames {
        max_seq = Some(max_seq.map_or(f.seq, |m| m.max(f.seq)));
        let ts = chrono::DateTime::from_timestamp_millis(f.ts)
            .ok_or_else(|| proto_err(format!("seq {}: ts out of range", f.seq)))?;
        let mut sections: Vec<(&str, serde_json::Value)> = Vec::new();
        if let Some(a) = &f.activity {
            let mut data =
                serde_json::to_value(a).map_err(|e| proto_err(e.to_string()))?;
            if let Some(b) = f.battery {
                data["battery"] = b.into();
            }
            sections.push(("activity", data));
        }
        if let Some(l) = &f.location {
            let mut data =
                serde_json::to_value(l).map_err(|e| proto_err(e.to_string()))?;
            if f.activity.is_none() {
                if let Some(b) = f.battery {
                    data["battery"] = b.into();
                }
            }
            sections.push(("location", data));
        }
        for (typ, data) in sections {
            let r = sqlx::query(
                "INSERT INTO records
                 (device_id, participant_id, session_id, boot_id, seq, ts, dur_ms, type, schema_version, data)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)
                 ON CONFLICT (device_id, boot_id, seq, type) DO NOTHING",
            )
            .bind(device_id)
            .bind(participant_id)
            .bind(session_id)
            .bind(packet.boot_id)
            .bind(f.seq)
            .bind(ts)
            .bind(f.dur)
            .bind(typ)
            .bind(f.v as i16)
            .bind(data)
            .execute(&mut *tx)
            .await?;
            rows_inserted += r.rows_affected();
        }
    }
    tx.commit().await?;
    Ok(StoredSummary {
        rows_inserted,
        max_seq,
    })
}
