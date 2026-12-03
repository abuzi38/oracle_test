//! Preserve the original storage error and never reuse an uncertain transaction.
use super::*;

impl Store {
    pub(super) fn write<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        ensure!(
            !self.poisoned.get(),
            "database rollback failed; reopen required"
        );
        if !self.db.is_autocommit() {
            return f();
        }
        self.db.execute_batch("BEGIN IMMEDIATE")?;
        let result = f().and_then(|value| {
            self.db.execute_batch("COMMIT")?;
            Ok(value)
        });
        match result {
            Ok(value) => Ok(value),
            Err(error) => {
                // SQLITE_FULL and I/O errors may already have rolled back the
                // transaction. A second ROLLBACK must not mask that root cause.
                if !self.db.is_autocommit()
                    && let Err(rollback) = self.db.execute_batch("ROLLBACK")
                {
                    self.poisoned.set(true);
                    return Err(error.context(format!(
                        "database rollback failed ({rollback}); reopen required"
                    )));
                }
                Err(error)
            }
        }
    }
}
