use std::path::Path;

use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use tdm_core::{EngineError, TaskId, TaskRecord};

const TASKS_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("tasks");
const BITMAP_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("bitmaps");
const META_TABLE: TableDefinition<&str, &str> = TableDefinition::new("resume_meta");

/// ACID `redb` persistence backing task history and crash/pause resume bitmaps.
pub struct PersistenceStore {
    db: Database,
}

impl PersistenceStore {
    pub fn open(path: &Path) -> Result<Self, EngineError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let db = Database::create(path).map_err(|e| EngineError::Persistence(e.to_string()))?;
        let write_txn = db
            .begin_write()
            .map_err(|e| EngineError::Persistence(e.to_string()))?;
        {
            let _ = write_txn
                .open_table(TASKS_TABLE)
                .map_err(|e| EngineError::Persistence(e.to_string()))?;
            let _ = write_txn
                .open_table(BITMAP_TABLE)
                .map_err(|e| EngineError::Persistence(e.to_string()))?;
            let _ = write_txn
                .open_table(META_TABLE)
                .map_err(|e| EngineError::Persistence(e.to_string()))?;
        }
        write_txn
            .commit()
            .map_err(|e| EngineError::Persistence(e.to_string()))?;
        Ok(Self { db })
    }

    #[cfg(test)]
    pub fn open_in_memory_temp() -> Result<(Self, tempfile::TempDir), EngineError> {
        // Fallback temp database if caller wants ephemeral persistence in tests.
        let dir = tempfile::Builder::new()
            .prefix("tdm-redb-")
            .tempdir()
            .map_err(EngineError::Io)?;
        let store = Self::open(&dir.path().join("state.redb"))?;
        Ok((store, dir))
    }

    pub fn save_task(&self, record: &TaskRecord) -> Result<(), EngineError> {
        let bytes = serde_json::to_vec(record)
            .map_err(|e| EngineError::Persistence(format!("serialize task: {e}")))?;
        let write_txn = self
            .db
            .begin_write()
            .map_err(|e| EngineError::Persistence(e.to_string()))?;
        {
            let mut table = write_txn
                .open_table(TASKS_TABLE)
                .map_err(|e| EngineError::Persistence(e.to_string()))?;
            table
                .insert(record.id.0.as_str(), bytes.as_slice())
                .map_err(|e| EngineError::Persistence(e.to_string()))?;
        }
        write_txn
            .commit()
            .map_err(|e| EngineError::Persistence(e.to_string()))?;
        Ok(())
    }

    pub fn load_all_tasks(&self) -> Result<Vec<TaskRecord>, EngineError> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(|e| EngineError::Persistence(e.to_string()))?;
        let table = read_txn
            .open_table(TASKS_TABLE)
            .map_err(|e| EngineError::Persistence(e.to_string()))?;

        let mut out = Vec::new();
        let iter = table
            .iter()
            .map_err(|e| EngineError::Persistence(e.to_string()))?;
        for entry in iter {
            let (_k, v) = entry.map_err(|e| EngineError::Persistence(e.to_string()))?;
            let rec: TaskRecord = serde_json::from_slice(v.value())
                .map_err(|e| EngineError::Persistence(format!("decode task: {e}")))?;
            out.push(rec);
        }
        out.sort_by(|a, b| b.created_at_ms.cmp(&a.created_at_ms));
        Ok(out)
    }

    pub fn load_task(&self, id: &TaskId) -> Result<Option<TaskRecord>, EngineError> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(|e| EngineError::Persistence(e.to_string()))?;
        let table = read_txn
            .open_table(TASKS_TABLE)
            .map_err(|e| EngineError::Persistence(e.to_string()))?;
        let val = table
            .get(id.0.as_str())
            .map_err(|e| EngineError::Persistence(e.to_string()))?;
        match val {
            Some(bytes) => {
                let rec: TaskRecord = serde_json::from_slice(bytes.value())
                    .map_err(|e| EngineError::Persistence(format!("decode task: {e}")))?;
                Ok(Some(rec))
            }
            None => Ok(None),
        }
    }

    pub fn delete_task(&self, id: &TaskId) -> Result<(), EngineError> {
        let write_txn = self
            .db
            .begin_write()
            .map_err(|e| EngineError::Persistence(e.to_string()))?;
        {
            let mut tasks = write_txn
                .open_table(TASKS_TABLE)
                .map_err(|e| EngineError::Persistence(e.to_string()))?;
            tasks
                .remove(id.0.as_str())
                .map_err(|e| EngineError::Persistence(e.to_string()))?;

            let mut bitmaps = write_txn
                .open_table(BITMAP_TABLE)
                .map_err(|e| EngineError::Persistence(e.to_string()))?;
            let mut meta = write_txn
                .open_table(META_TABLE)
                .map_err(|e| EngineError::Persistence(e.to_string()))?;
            remove_prefixed_keys_bytes(&mut bitmaps, &id.0)?;
            remove_prefixed_keys_str(&mut meta, &id.0)?;
        }
        write_txn
            .commit()
            .map_err(|e| EngineError::Persistence(e.to_string()))?;
        Ok(())
    }

    /// Removes all persisted bitmaps and resume validators belonging to `id` (e.g. on completion/cancel).
    pub fn delete_task_bitmaps(&self, id: &TaskId) -> Result<(), EngineError> {
        let write_txn = self
            .db
            .begin_write()
            .map_err(|e| EngineError::Persistence(e.to_string()))?;
        {
            let mut bitmaps = write_txn
                .open_table(BITMAP_TABLE)
                .map_err(|e| EngineError::Persistence(e.to_string()))?;
            let mut meta = write_txn
                .open_table(META_TABLE)
                .map_err(|e| EngineError::Persistence(e.to_string()))?;
            remove_prefixed_keys_bytes(&mut bitmaps, &id.0)?;
            remove_prefixed_keys_str(&mut meta, &id.0)?;
        }
        write_txn
            .commit()
            .map_err(|e| EngineError::Persistence(e.to_string()))?;
        Ok(())
    }

    pub fn save_resume_validator(&self, key: &str, validator: &str) -> Result<(), EngineError> {
        let write_txn = self
            .db
            .begin_write()
            .map_err(|e| EngineError::Persistence(e.to_string()))?;
        {
            let mut table = write_txn
                .open_table(META_TABLE)
                .map_err(|e| EngineError::Persistence(e.to_string()))?;
            table
                .insert(key, validator)
                .map_err(|e| EngineError::Persistence(e.to_string()))?;
        }
        write_txn
            .commit()
            .map_err(|e| EngineError::Persistence(e.to_string()))?;
        Ok(())
    }

    pub fn load_resume_validator(&self, key: &str) -> Result<Option<String>, EngineError> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(|e| EngineError::Persistence(e.to_string()))?;
        let table = read_txn
            .open_table(META_TABLE)
            .map_err(|e| EngineError::Persistence(e.to_string()))?;
        let val = table
            .get(key)
            .map_err(|e| EngineError::Persistence(e.to_string()))?;
        Ok(val.map(|g| g.value().to_string()))
    }

    pub fn save_bitmap(&self, key: &str, total_blocks: u32, words: &[u64]) -> Result<(), EngineError> {
        let mut buf = Vec::with_capacity(4 + words.len() * 8);
        buf.extend_from_slice(&total_blocks.to_le_bytes());
        for w in words {
            buf.extend_from_slice(&w.to_le_bytes());
        }

        let write_txn = self
            .db
            .begin_write()
            .map_err(|e| EngineError::Persistence(e.to_string()))?;
        {
            let mut table = write_txn
                .open_table(BITMAP_TABLE)
                .map_err(|e| EngineError::Persistence(e.to_string()))?;
            table
                .insert(key, buf.as_slice())
                .map_err(|e| EngineError::Persistence(e.to_string()))?;
        }
        write_txn
            .commit()
            .map_err(|e| EngineError::Persistence(e.to_string()))?;
        Ok(())
    }

    pub fn load_bitmap(&self, key: &str) -> Result<Option<(u32, Vec<u64>)>, EngineError> {
        let read_txn = self
            .db
            .begin_read()
            .map_err(|e| EngineError::Persistence(e.to_string()))?;
        let table = read_txn
            .open_table(BITMAP_TABLE)
            .map_err(|e| EngineError::Persistence(e.to_string()))?;
        let Some(guard) = table
            .get(key)
            .map_err(|e| EngineError::Persistence(e.to_string()))?
        else {
            return Ok(None);
        };
        let bytes = guard.value();
        if bytes.len() < 4 || (bytes.len() - 4) % 8 != 0 {
            return Err(EngineError::Persistence("corrupted bitmap entry".to_string()));
        }
        let total_blocks = u32::from_le_bytes(bytes[..4].try_into().unwrap());
        let words = bytes[4..]
            .chunks_exact(8)
            .map(|c| u64::from_le_bytes(c.try_into().unwrap()))
            .collect();
        Ok(Some((total_blocks, words)))
    }
}

fn remove_prefixed_keys_bytes(
    table: &mut redb::Table<'_, &str, &[u8]>,
    task_id: &str,
) -> Result<(), EngineError> {
    let prefix = format!("{task_id}:");
    let mut keys = Vec::new();
    for entry in table
        .iter()
        .map_err(|e| EngineError::Persistence(e.to_string()))?
    {
        let (k, _) = entry.map_err(|e| EngineError::Persistence(e.to_string()))?;
        let ks = k.value();
        if ks == task_id || ks.starts_with(&prefix) {
            keys.push(ks.to_string());
        }
    }
    for k in keys {
        table
            .remove(k.as_str())
            .map_err(|e| EngineError::Persistence(e.to_string()))?;
    }
    Ok(())
}

fn remove_prefixed_keys_str(
    table: &mut redb::Table<'_, &str, &str>,
    task_id: &str,
) -> Result<(), EngineError> {
    let prefix = format!("{task_id}:");
    let mut keys = Vec::new();
    for entry in table
        .iter()
        .map_err(|e| EngineError::Persistence(e.to_string()))?
    {
        let (k, _) = entry.map_err(|e| EngineError::Persistence(e.to_string()))?;
        let ks = k.value();
        if ks == task_id || ks.starts_with(&prefix) {
            keys.push(ks.to_string());
        }
    }
    for k in keys {
        table
            .remove(k.as_str())
            .map_err(|e| EngineError::Persistence(e.to_string()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delete_task_removes_prefixed_bitmaps_and_validators() {
        let (store, _tmp) = PersistenceStore::open_in_memory_temp().unwrap();
        let id = TaskId::new();
        let single_k = format!("{}:single", id.0);
        let video_k = format!("{}:video", id.0);
        let audio_k = format!("{}:audio", id.0);
        store.save_bitmap(&single_k, 8, &[0b1111]).unwrap();
        store.save_bitmap(&video_k, 8, &[0b11]).unwrap();
        store.save_bitmap(&audio_k, 8, &[0b1]).unwrap();
        store.save_resume_validator(&single_k, "etag:\"abc\"").unwrap();

        store.delete_task(&id).unwrap();

        assert!(store.load_bitmap(&single_k).unwrap().is_none());
        assert!(store.load_bitmap(&video_k).unwrap().is_none());
        assert!(store.load_bitmap(&audio_k).unwrap().is_none());
        assert!(store.load_resume_validator(&single_k).unwrap().is_none());
    }
}
