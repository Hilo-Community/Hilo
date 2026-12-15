//! SQLite owns transactions and WAL recovery. The in-memory graph and term
//! statistics are reconstructed from the sanitized rows when a workspace opens.
use super::*;
use rusqlite::{params, OptionalExtension, Transaction};

pub(super) fn connect(path: &Path) -> Result<Connection, ContextStorageError> {
    let io = |source| ContextStorageError::Io {
        path: path.to_owned(),
        source,
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(io)?;
    }
    let open = || -> rusqlite::Result<Connection> {
        let db = Connection::open(path)?;
        db.execute_batch(SQLITE_CONTEXT_SCHEMA_DDL)?;
        Ok(db)
    };
    match open() {
        Ok(db) => Ok(db),
        Err(error)
            if matches!(
                error.sqlite_error_code(),
                Some(rusqlite::ErrorCode::NotADatabase | rusqlite::ErrorCode::DatabaseCorrupt)
            ) =>
        {
            // Preserve incompatible caches (including the old binary format).
            // Never replace a locked database or treat an I/O failure as corruption.
            let backup = tempfile::Builder::new()
                .prefix("previous-index-")
                .tempdir_in(
                    path.parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or(Path::new(".")),
                )
                .map_err(io)?
                .keep();
            for suffix in ["", "-wal", "-shm"] {
                let mut file = path.as_os_str().to_owned();
                file.push(suffix);
                match std::fs::rename(file, backup.join(format!("index{suffix}"))) {
                    Err(e) if !suffix.is_empty() && e.kind() == std::io::ErrorKind::NotFound => (),
                    result => result.map_err(io)?,
                }
            }
            Ok(open()?)
        }
        Err(error) => Err(error.into()),
    }
}

impl SqliteWalContextEngine {
    fn connection(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.database.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn insert_file(
        &self,
        tx: &Transaction<'_>,
        file: &SqliteFileRow,
    ) -> Result<(), ContextStorageError> {
        tx.execute(
            "INSERT INTO files VALUES (?1,?2)",
            params![file.file_path, bincode::serialize(file)?],
        )?;
        let mut chunks = tx.prepare_cached("INSERT INTO ast_chunks VALUES (?1,?2,?3)")?;
        let mut terms = tx.prepare_cached(
            "INSERT INTO fts_chunks(rowid,chunk_id,file_path,tokenized_content)
             VALUES (?1,?2,?3,?4)",
        )?;
        for chunk in self.chunks_of_file(&file.file_path) {
            let fts = &self.fts_chunks[&chunk.chunk_id];
            chunks.execute(params![
                chunk.chunk_id,
                file.file_path,
                bincode::serialize(&(chunk, fts))?
            ])?;
            terms.execute(params![
                tx.last_insert_rowid(),
                chunk.chunk_id,
                file.file_path,
                fts.tokenized_content
            ])?;
        }
        Ok(())
    }

    pub(super) fn persist_full_snapshot(&self) -> Result<(), ContextStorageError> {
        let mut db = self.connection();
        let tx = db.transaction()?;
        tx.execute_batch("DELETE FROM fts_chunks; DELETE FROM files;")?;
        tx.execute(
            "INSERT OR REPLACE INTO metadata VALUES (1,?1)",
            [&self.active_git_branch],
        )?;
        for file in self.files.values() {
            self.insert_file(&tx, file)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(super) fn persist_file(&self, path: &str) -> Result<(), ContextStorageError> {
        let mut db = self.connection();
        let tx = db.transaction()?;
        tx.execute("DELETE FROM fts_chunks WHERE rowid IN (SELECT rowid FROM ast_chunks WHERE file_path=?1)",[path])?;
        tx.execute("DELETE FROM files WHERE file_path=?1", [path])?;
        if let Some(file) = self.files.get(path) {
            self.insert_file(&tx, file)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(super) fn truncate_wal(&self) -> Result<(), ContextStorageError> {
        let busy: i32 =
            self.connection()
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
        if busy != 0 {
            return Err(ContextStorageError::Io {
                path: self.wal_path.clone(),
                source: std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "context index has active readers",
                ),
            });
        }
        Ok(())
    }

    pub(super) fn restore_index(&mut self) -> Result<(), ContextStorageError> {
        let db = self.database.get_mut().unwrap_or_else(|e| e.into_inner());
        let branch: Option<String> = db
            .query_row("SELECT branch FROM metadata WHERE id=1", [], |row| {
                row.get(0)
            })
            .optional()?;
        if branch.as_ref() != Some(&self.active_git_branch) {
            return self.persist_full_snapshot();
        }
        let tx = db.transaction()?;
        let mut excluded = false;
        {
            let mut files = tx.prepare("SELECT payload FROM files")?;
            let mut rows = files.query([])?;
            while let Some(row) = rows.next()? {
                let file: SqliteFileRow = bincode::deserialize(&row.get::<_, Vec<u8>>(0)?)?;
                if self.scanner.check_path_acl(&file.file_path).is_err() {
                    excluded = true;
                    continue;
                }
                self.files.insert(file.file_path.clone(), file);
            }
            let mut chunks = tx.prepare("SELECT payload FROM ast_chunks")?;
            let mut rows = chunks.query([])?;
            while let Some(row) = rows.next()? {
                let (chunk, fts): (SqliteAstChunkRow, SqliteFtsChunkRow) =
                    bincode::deserialize(&row.get::<_, Vec<u8>>(0)?)?;
                if !self.files.contains_key(&chunk.file_path) {
                    continue;
                }
                self.ast_chunks.insert(chunk.chunk_id.clone(), chunk);
                self.fts_chunks.insert(fts.chunk_id.clone(), fts);
            }
        }
        tx.commit()?;
        self.rebuild_inverted_postings();
        self.rebuild_impact_analyzer_from_chunks();
        if excluded {
            self.persist_full_snapshot()?;
        }
        Ok(())
    }

    pub(super) fn candidates(&self, terms: &[String]) -> rusqlite::Result<BTreeSet<String>> {
        let db = self.connection();
        let mut query =
            db.prepare_cached("SELECT chunk_id FROM fts_chunks WHERE fts_chunks MATCH ?1")?;
        let mut hits = BTreeSet::new();
        for term in terms {
            let prefix = if term.len() >= 3 { "*" } else { "" };
            let pattern = format!(r#""{}"{}"#, term.replace('"', "\"\""), prefix);
            for row in query.query_map([pattern], |row| row.get::<_, String>(0))? {
                hits.insert(row?);
            }
        }
        Ok(hits)
    }
}
