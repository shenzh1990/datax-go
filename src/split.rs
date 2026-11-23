use crate::db::{Conn, DbKind};
use crate::record::Column;
use anyhow::{Context, Result, bail, ensure};

pub fn queries(
    kind: &DbKind,
    conn: &mut dyn Conn,
    table: &str,
    columns: &str,
    where_clause: Option<&str>,
    split_pk: &str,
    count: usize,
) -> Result<Vec<String>> {
    let split_pk = split_pk.trim();
    ensure!(
        valid_identifier(kind, split_pk),
        "splitPk must be a column name"
    );
    ensure!(count > 0, "splitPk requires at least one channel");

    let filter = where_clause
        .map(str::trim)
        .filter(|filter| !filter.is_empty())
        .map(|filter| format!(" WHERE ({filter})"))
        .unwrap_or_default();
    let bounds = conn
        .query(&format!(
            "SELECT MIN({split_pk}), MAX({split_pk}) FROM {table}{filter}"
        ))
        .context("Failed to read splitPk bounds")?;
    let select = format!("SELECT {columns} FROM {table}{filter}");
    let [record] = bounds.as_slice() else {
        bail!("Expected one row of splitPk bounds");
    };
    let (key, min, max) = match record.columns.as_slice() {
        [Column::Null, Column::Null] => return Ok(vec![select]),
        // shortcut: hash text without embedding source values in SQL, add ordered text ranges if scan cost warrants it.
        [Column::String(_), Column::String(_)] => {
            let hash = match kind {
                DbKind::MySQL => format!("CRC32(CAST({split_pk} AS BINARY))"),
                DbKind::Postgres => {
                    format!(
                        "(hashtext(CAST({split_pk} AS text) COLLATE \"C\")::bigint + 2147483648)"
                    )
                }
                DbKind::Oracle => {
                    format!("CASE WHEN {split_pk} IS NOT NULL THEN ORA_HASH({split_pk}) END")
                }
            };
            (hash, 0, i128::from(u32::MAX))
        }
        [min, max] => (
            split_pk.to_owned(),
            integer_bound(min)?,
            integer_bound(max)?,
        ),
        _ => bail!("Expected two splitPk bounds"),
    };
    ensure!(min <= max, "splitPk minimum is greater than its maximum");

    let distance = max.abs_diff(min);
    let count = (count as u128).min(distance.saturating_add(1));
    if count == 1 {
        return Ok(vec![select]);
    }

    // Divide the inclusive width without overflowing when both i128 extremes are present.
    let step = distance / count;
    let remainder = distance % count + 1;
    let separator = if filter.is_empty() {
        " WHERE "
    } else {
        " AND "
    };
    let mut queries = Vec::new();
    queries.try_reserve_exact(count as usize)?;
    let mut lower = min;

    // The outer ranges are open-ended and only the first range owns NULLs.
    for index in 0..count {
        let predicate = if index == count - 1 {
            format!("{key} >= {lower}")
        } else {
            let upper = lower
                .checked_add_unsigned(step + u128::from(index < remainder))
                .context("splitPk range exceeds supported integer bounds")?;
            let predicate = if index == 0 {
                format!("{key} < {upper} OR {split_pk} IS NULL")
            } else {
                format!("{key} >= {lower} AND {key} < {upper}")
            };
            lower = upper;
            predicate
        };
        queries.push(format!("{select}{separator}({predicate})"));
    }
    Ok(queries)
}

fn integer_bound(column: &Column) -> Result<i128> {
    let error = "splitPk requires integer bounds representable as signed 128-bit values";
    match column {
        Column::Long(value) => Ok(i128::from(*value)),
        Column::Decimal(value) => value.parse().context(error),
        _ => bail!(error),
    }
}

fn valid_identifier(kind: &DbKind, name: &str) -> bool {
    let quote = match kind {
        DbKind::MySQL => '`',
        DbKind::Postgres | DbKind::Oracle => '"',
    };
    if let Some(inner) = name
        .strip_prefix(quote)
        .and_then(|name| name.strip_suffix(quote))
    {
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\0' || (c == quote && chars.next() != Some(quote)) {
                return false;
            }
        }
        return !inner.is_empty();
    }

    let mut chars = name.chars();
    chars.next().is_some_and(|c| c == '_' || c.is_alphabetic())
        && chars.all(|c| {
            c.is_alphanumeric()
                || matches!(c, '_' | '$')
                || (c == '#' && matches!(kind, DbKind::Oracle))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::Record;

    struct FakeConn {
        bounds: Vec<Column>,
        sql: Vec<String>,
    }

    impl FakeConn {
        fn new(min: Column, max: Column) -> Self {
            Self {
                bounds: vec![min, max],
                sql: Vec::new(),
            }
        }
    }

    impl Conn for FakeConn {
        fn execute(&mut self, _: &str) -> Result<()> {
            unreachable!("split planning cannot write to the database")
        }

        fn query(&mut self, sql: &str) -> Result<Vec<Record>> {
            self.sql.push(sql.to_owned());
            Ok(vec![Record::new(self.bounds.clone())])
        }

        fn insert_batch(&mut self, _: &str, _: &[String], _: &[Record]) -> Result<usize> {
            unreachable!("split planning cannot write to the database")
        }
    }

    #[test]
    fn splits_filter_and_nulls_into_disjoint_ranges() {
        let mut conn = FakeConn::new(Column::Long(-4), Column::Long(5));
        let actual = queries(
            &DbKind::Postgres,
            &mut conn,
            "source",
            "id, status",
            Some("active OR pending"),
            "id",
            3,
        )
        .unwrap();

        assert_eq!(
            conn.sql,
            ["SELECT MIN(id), MAX(id) FROM source WHERE (active OR pending)"]
        );
        assert_eq!(
            actual,
            [
                "SELECT id, status FROM source WHERE (active OR pending) AND (id < 0 OR id IS NULL)",
                "SELECT id, status FROM source WHERE (active OR pending) AND (id >= 0 AND id < 3)",
                "SELECT id, status FROM source WHERE (active OR pending) AND (id >= 3)",
            ],
        );
    }

    #[test]
    fn handles_signed_extremes_and_unsigned_mysql_keys() {
        let mut conn = FakeConn::new(
            Column::Decimal(i128::MIN.to_string()),
            Column::Decimal(i128::MAX.to_string()),
        );
        assert_eq!(
            queries(&DbKind::Oracle, &mut conn, "t", "*", None, "id", 2).unwrap(),
            [
                "SELECT * FROM t WHERE (id < 0 OR id IS NULL)",
                "SELECT * FROM t WHERE (id >= 0)",
            ],
        );

        let max = i128::from(u64::MAX);
        let mut conn = FakeConn::new(
            Column::Decimal((max - 1).to_string()),
            Column::Decimal(max.to_string()),
        );
        assert_eq!(
            queries(&DbKind::MySQL, &mut conn, "t", "*", None, "`order`", 4).unwrap(),
            [
                format!("SELECT * FROM t WHERE (`order` < {max} OR `order` IS NULL)"),
                format!("SELECT * FROM t WHERE (`order` >= {max})"),
            ],
        );
    }

    #[test]
    fn returns_one_query_for_empty_all_null_or_single_key_bounds() {
        for mut conn in [
            FakeConn::new(Column::Null, Column::Null),
            FakeConn::new(Column::Long(7), Column::Long(7)),
        ] {
            assert_eq!(
                queries(&DbKind::Postgres, &mut conn, "t", "*", Some(" "), "id", 4).unwrap(),
                ["SELECT * FROM t"],
            );
        }
    }

    #[test]
    fn partitions_text_with_database_hashes_without_interpolating_keys() {
        for (kind, hash) in [
            (DbKind::MySQL, "CRC32(CAST(id AS BINARY))"),
            (
                DbKind::Postgres,
                "(hashtext(CAST(id AS text) COLLATE \"C\")::bigint + 2147483648)",
            ),
            (
                DbKind::Oracle,
                "CASE WHEN id IS NOT NULL THEN ORA_HASH(id) END",
            ),
        ] {
            let mut conn = FakeConn::new(
                Column::String("O'Reilly".into()),
                Column::String("汉字\\ ".into()),
            );
            assert_eq!(
                queries(&kind, &mut conn, "t", "*", None, "id", 2).unwrap(),
                [
                    format!("SELECT * FROM t WHERE ({hash} < 2147483648 OR id IS NULL)"),
                    format!("SELECT * FROM t WHERE ({hash} >= 2147483648)"),
                ],
            );
        }
    }

    #[test]
    fn rejects_unsupported_bounds_and_invalid_identifiers() {
        let mut conn = FakeConn::new(Column::Double(1.25), Column::Double(1.75));
        assert!(queries(&DbKind::Oracle, &mut conn, "t", "*", None, "\"key\" + 1", 2).is_err());
        assert!(conn.sql.is_empty());
        let error = queries(&DbKind::Oracle, &mut conn, "t", "*", None, "\"key\"", 2).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("splitPk requires integer bounds")
        );
        assert_eq!(conn.sql, ["SELECT MIN(\"key\"), MAX(\"key\") FROM t"]);
    }
}
