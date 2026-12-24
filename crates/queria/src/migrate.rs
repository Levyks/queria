//! SQL files that bring a database to the current schema: which ones exist, and which ones
//! a database still needs. Adapters run them.

use crate::error::{Error, Result};

/// One SQL file, applied once to each database.
#[derive(Clone, Copy, Debug)]
pub struct Migration<'a> {
    /// The file name, `V<number>__<description>.sql`. The number gives the order.
    pub name: &'a str,
    pub sql: &'a str,
}

/// A migration that a database had before.
#[derive(Clone, Debug)]
pub struct Applied {
    pub version: i64,
    pub name: String,
    pub checksum: String,
    /// False when it stopped halfway.
    pub finished: bool,
}

impl Migration<'_> {
    /// The name without folders.
    pub fn file(&self) -> &str {
        self.name.rsplit(['/', '\\']).next().unwrap_or(self.name)
    }

    /// The number in the file's name.
    pub fn version(&self) -> Result<i64> {
        let version = self.file().strip_prefix('V').and_then(|rest| rest.split_once("__"));
        version.and_then(|(number, _)| number.parse().ok()).ok_or_else(|| {
            let message = format!("`{}` isn't named like `V1__description.sql`", self.file());
            Error::Migration(message)
        })
    }

    /// Changes when the SQL does, but not when only its line endings do.
    pub fn checksum(&self) -> String {
        // FNV-1a: stable across versions and platforms, which `Hasher` isn't.
        let bytes = self.sql.bytes().filter(|b| *b != b'\r');
        let hash = bytes.fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
        format!("{hash:016x}")
    }
}

/// The migrations with their versions, in order. Two with one number are an error.
pub fn sorted<'m, 's>(migrations: &'m [Migration<'s>]) -> Result<Vec<(i64, &'m Migration<'s>)>> {
    let versions = migrations.iter().map(|m| Ok((m.version()?, m)));
    let mut sorted = versions.collect::<Result<Vec<_>>>()?;
    sorted.sort_by_key(|(version, _)| *version);
    if let Some(pair) = sorted.windows(2).find(|pair| pair[0].0 == pair[1].0) {
        let (a, b) = (pair[0].1.file(), pair[1].1.file());
        let message = format!("`{a}` and `{b}` have the same number");
        return Err(Error::Migration(message));
    }
    Ok(sorted)
}

/// Whether a database still needs a migration, given the ones it had, by version.
///
/// Changing one that was applied is an error. So are one that is older than the latest, and
/// anything after one that stopped halfway.
pub fn needed(version: i64, migration: &Migration<'_>, applied: &[Applied]) -> Result<bool> {
    let file = migration.file();
    if let Some(broken) = applied.iter().find(|a| !a.finished) {
        return Err(Error::Migration(format!(
            "`{}` stopped halfway earlier; repair the database, then delete version {} from \
             queria_migrations",
            broken.name, broken.version
        )));
    }
    if let Some(earlier) = applied.iter().find(|a| a.version == version) {
        if earlier.checksum != migration.checksum() {
            return Err(Error::Migration(format!("`{file}` was changed after it ran")));
        }
        return Ok(false);
    }
    match applied.last() {
        Some(latest) if version < latest.version => Err(Error::Migration(format!(
            "`{file}` is older than version {}, which already ran",
            latest.version
        ))),
        _ => Ok(true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_and_history() {
        let migration = |name| Migration { name, sql: "x;\r\ny" };
        let list = [migration("m/V10__b.sql"), migration("m/V2__a.sql")];
        let list = sorted(&list).unwrap();
        assert_eq!(list.iter().map(|(v, _)| *v).collect::<Vec<_>>(), [2, 10]);
        assert!(sorted(&[migration("V1__a.sql"), migration("V01__b.sql")]).is_err());
        assert!(migration("1_a.sql").version().is_err());

        let had = |version, checksum: &str, finished| Applied {
            version,
            name: "earlier".to_owned(),
            checksum: checksum.to_owned(),
            finished,
        };
        let one = migration("V2__a.sql");
        let same = Migration { sql: "x;\ny", ..one }.checksum();
        assert!(needed(2, &one, &[]).unwrap());
        assert!(!needed(2, &one, &[had(2, &same, true)]).unwrap());
        let error = |applied| needed(2, &one, &[applied]).unwrap_err().to_string();
        assert!(error(had(2, "other", true)).contains("was changed after it ran"));
        assert!(error(had(3, "other", true)).contains("older than version 3"));
        assert!(error(had(1, "other", false)).contains("stopped halfway"));
    }
}
