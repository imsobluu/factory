use crate::{Result, SqliteStore, StoreError};
use factory_core::Uuid;
use rusqlite::params;

impl SqliteStore {
    pub fn begin_discovery(&self, repo: &str, occurrence: &str, id: Uuid) -> Result<bool> {
        const CLAIM:&str="INSERT INTO discovery(repo,occurrence,token,status,expires)
            SELECT ?1,?2,?3,'running',unixepoch()+1200
            WHERE NOT EXISTS (SELECT 1 FROM discovery WHERE status='running' AND expires>unixepoch())
            ON CONFLICT(repo,occurrence) DO UPDATE SET token=excluded.token,status='running',expires=excluded.expires
            WHERE discovery.status='running' AND discovery.expires<=unixepoch()";
        self.write(|db| {
            let acquired = db.execute(CLAIM, params![repo, occurrence, id.to_string()])?;
            Ok(acquired == 1)
        })
    }

    pub fn finish_discovery(&self, id: Uuid, status: &str, base: &str, report: &str) -> Result<()> {
        self.write(|db| finish(db, id, status, base, report))
    }

    pub fn confirm_discovery(
        &self,
        id: Uuid,
        base: &str,
        event: &factory_core::IntakeEvent,
        run: Option<&factory_core::NewRun>,
    ) -> Result<factory_core::IntakeDecision> {
        self.write(|db| {
            let repo: String = db.query_row(
                "SELECT repo FROM discovery WHERE token=?",
                [id.to_string()],
                |r| r.get(0),
            )?;
            if repo != event.repo {
                return Err(StoreError::Invalid("discovery repository mismatch"));
            }
            finish(db, id, "confirmed", base, &event.detail)?;
            crate::record_intake_in(db, event, run)
        })
    }
}

fn finish(
    db: &rusqlite::Connection,
    id: Uuid,
    status: &str,
    base: &str,
    report: &str,
) -> Result<()> {
    const UPDATE: &str = "UPDATE discovery SET status=?2,base=?3,report=?4
        WHERE token=?1 AND status='running' AND expires>unixepoch()";
    if db.execute(UPDATE, params![id.to_string(), status, base, report])? != 1 {
        return Err(StoreError::LostLease);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_discovery_per_slot_and_fenced_completion() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let db = SqliteStore::open(&path).unwrap();
        let id = Uuid::new_v4();
        assert!(db.begin_discovery("app", "hour1", id).unwrap());
        assert!(!db.begin_discovery("app", "hour2", Uuid::new_v4()).unwrap());
        assert!(
            db.finish_discovery(Uuid::new_v4(), "clean", "abc", "")
                .is_err()
        );
        db.finish_discovery(id, "clean", "abc", "").unwrap();
        let db = SqliteStore::open(path).unwrap();
        assert!(!db.begin_discovery("app", "hour1", Uuid::new_v4()).unwrap());
        assert!(db.begin_discovery("app", "hour2", Uuid::new_v4()).unwrap());
    }
}
