use crate::db::{Conn, jdbc_url, parse_jdbc_url};
use crate::record::{Column, Record};
use anyhow::{Context, Result, bail};
use mysql::consts::ColumnType;
use mysql::prelude::Queryable;
use mysql::{OptsBuilder, Value};

struct MySqlConn {
    conn: mysql::Conn,
    write_mode: WriteMode,
}

#[derive(Debug, PartialEq, Eq)]
enum WriteMode {
    Insert,
    Replace,
    Update,
}

impl WriteMode {
    fn from_config(cfg: &serde_json::Value) -> Result<Self> {
        let value = &cfg["parameter"]["writeMode"];
        if value.is_null() {
            return Ok(Self::Insert);
        }
        match value
            .as_str()
            .map(|mode| mode.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("insert") => Ok(Self::Insert),
            Some("replace") => Ok(Self::Replace),
            Some("update") => Ok(Self::Update),
            _ => bail!("MySQL writer writeMode must be insert, replace, or update"),
        }
    }

    fn sql_parts(&self, table: &str, columns: &[String]) -> (String, String) {
        let verb = if *self == Self::Replace {
            "REPLACE"
        } else {
            "INSERT"
        };
        let prefix = format!("{verb} INTO {table} ({}) VALUES ", columns.join(", "));
        let suffix = if *self == Self::Update {
            let assignments = columns
                .iter()
                .map(|column| format!("{column}=VALUES({column})"))
                .collect::<Vec<_>>()
                .join(", ");
            format!(" ON DUPLICATE KEY UPDATE {assignments}")
        } else {
            String::new()
        };
        (prefix, suffix)
    }
}

pub(super) fn validate_writer(cfg: &serde_json::Value) -> Result<()> {
    WriteMode::from_config(cfg)?;
    Ok(())
}

impl Conn for MySqlConn {
    fn execute(&mut self, sql: &str) -> Result<()> {
        self.conn.query_drop(sql)?;
        Ok(())
    }

    fn begin_read_only(&mut self) -> Result<()> {
        self.conn.query_drop("START TRANSACTION READ ONLY")?;
        Ok(())
    }

    fn query(&mut self, sql: &str) -> Result<Vec<Record>> {
        let mut records = Vec::new();
        self.read_rows(sql, &mut |record| {
            records.push(record);
            Ok(())
        })?;
        Ok(records)
    }

    fn read_rows(&mut self, sql: &str, visit: &mut dyn FnMut(Record) -> Result<()>) -> Result<()> {
        for row in self.conn.exec_iter(sql, ())? {
            let mut row = row?;
            let columns = (0..row.len())
                .map(|idx| {
                    let value = row
                        .take_opt::<Value, _>(idx)
                        .context("Missing MySQL column")??;
                    mysql_column(value, &row.columns_ref()[idx])
                })
                .collect::<Result<Vec<_>>>()?;
            visit(Record::new(columns))?;
        }
        Ok(())
    }

    fn insert_batch(
        &mut self,
        table: &str,
        columns: &[String],
        records: &[Record],
    ) -> Result<usize> {
        let placeholders = vec!["?"; columns.len()].join(", ");
        let row_sql = format!("({placeholders})");
        let (prefix, suffix) = self.write_mode.sql_parts(table, columns);
        let single_sql = format!("{prefix}{row_sql}{suffix}");
        let max_rows = (65_535 / columns.len().max(1)).clamp(1, 1_000);
        let mut inserted = 0;

        // Each chunk commits independently so retrying a rejected chunk preserves earlier writes.
        for chunk in records.chunks(max_rows) {
            let rows_sql = vec![row_sql.as_str(); chunk.len()].join(", ");
            let params = chunk
                .iter()
                .flat_map(|row| row.columns.iter().map(mysql_value))
                .collect::<Vec<_>>();
            let mut tx = self.conn.start_transaction(mysql::TxOpts::default())?;
            match tx.exec_drop(format!("{prefix}{rows_sql}{suffix}"), params) {
                Ok(()) => {
                    tx.commit()?;
                    // An upsert can affect zero or multiple rows for one record.
                    inserted += chunk.len();
                }
                Err(error) if is_row_error(&error) => {
                    tx.rollback()?;
                    let mut retry = self.conn.start_transaction(mysql::TxOpts::default())?;
                    for row in chunk {
                        let params = row.columns.iter().map(mysql_value).collect::<Vec<_>>();
                        match retry.exec_drop(&single_sql, params) {
                            Ok(()) => inserted += 1,
                            Err(error) if is_row_error(&error) => {
                                eprintln!("Dirty record: {error}")
                            }
                            Err(error) => return Err(error.into()),
                        }
                    }
                    retry.commit()?;
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(inserted)
    }
}

fn is_row_error(error: &mysql::Error) -> bool {
    matches!(error, mysql::Error::MySqlError(error) if error.state.starts_with("22") || error.state.starts_with("23") || error.code == 1366)
}

fn mysql_column(value: Value, metadata: &mysql::Column) -> Result<Column> {
    Ok(match value {
        Value::NULL => Column::Null,
        Value::Bytes(bytes) => match metadata.column_type() {
            ColumnType::MYSQL_TYPE_DECIMAL | ColumnType::MYSQL_TYPE_NEWDECIMAL => {
                Column::Decimal(String::from_utf8(bytes)?)
            }
            _ if metadata.character_set() == 63 => Column::Bytes(bytes),
            _ => Column::String(String::from_utf8(bytes)?),
        },
        Value::Int(n) => Column::Long(n),
        Value::UInt(n) => match i64::try_from(n) {
            Ok(n) => Column::Long(n),
            Err(_) => Column::Decimal(n.to_string()),
        },
        Value::Float(f) => Column::Double(f.into()),
        Value::Double(f) => Column::Double(f),
        Value::Date(y, m, d, _, _, _, _)
            if metadata.column_type() == ColumnType::MYSQL_TYPE_DATE =>
        {
            Column::Date(format!("{y:04}-{m:02}-{d:02}"))
        }
        Value::Date(y, m, d, h, min, s, us) => Column::DateTime(format!(
            "{y:04}-{m:02}-{d:02} {h:02}:{min:02}:{s:02}.{us:06}"
        )),
        Value::Time(negative, days, h, m, s, us) => {
            let sign = if negative { "-" } else { "" };
            let hours = days * 24 + u32::from(h);
            Column::Time(format!("{sign}{hours:02}:{m:02}:{s:02}.{us:06}"))
        }
    })
}

fn mysql_value(col: &Column) -> Value {
    match col {
        Column::Null => Value::NULL,
        Column::Long(n) => Value::Int(*n),
        Column::Double(f) => Value::Double(*f),
        Column::Decimal(s)
        | Column::String(s)
        | Column::Date(s)
        | Column::Time(s)
        | Column::DateTime(s) => Value::Bytes(s.as_bytes().to_vec()),
        Column::Bool(b) => Value::Int(i64::from(*b)),
        Column::Bytes(bytes) => Value::Bytes(bytes.clone()),
    }
}

pub fn connect(cfg: &serde_json::Value) -> Result<Box<dyn Conn>> {
    let write_mode = if cfg["name"] == "mysqlwriter" {
        WriteMode::from_config(cfg)?
    } else {
        WriteMode::Insert
    };
    let (host, port, db) = parse_jdbc_url(jdbc_url(cfg)?, "jdbc:mysql://", 3306)?;
    let username = cfg["parameter"]["username"].as_str().unwrap_or("");
    let password = cfg["parameter"]["password"].as_str().unwrap_or("");
    let opts = OptsBuilder::new()
        .ip_or_hostname(Some(host))
        .tcp_port(port)
        .prefer_socket(false)
        .db_name(Some(db))
        .user(Some(username))
        .pass(Some(password));
    Ok(Box::new(MySqlConn {
        conn: mysql::Conn::new(opts)?,
        write_mode,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_documented_write_modes() {
        assert_eq!(
            WriteMode::from_config(&json!({})).unwrap(),
            WriteMode::Insert
        );
        for (name, expected) in [
            ("insert", WriteMode::Insert),
            (" REPLACE ", WriteMode::Replace),
            ("uPdAtE", WriteMode::Update),
        ] {
            let cfg = json!({"parameter": {"writeMode": name}});
            assert_eq!(WriteMode::from_config(&cfg).unwrap(), expected);
        }
        for value in [json!(""), json!("insert ignore"), json!(3)] {
            assert!(validate_writer(&json!({"parameter": {"writeMode": value}})).is_err());
        }
    }

    #[test]
    fn update_reuses_insert_values_for_every_configured_column() {
        let columns = ["id".to_owned(), "`name`".to_owned()];
        let (prefix, suffix) = WriteMode::Update.sql_parts("users", &columns);
        assert_eq!(
            format!("{prefix}(?, ?), (?, ?){suffix}"),
            "INSERT INTO users (id, `name`) VALUES (?, ?), (?, ?) ON DUPLICATE KEY UPDATE id=VALUES(id), `name`=VALUES(`name`)"
        );
        assert_eq!(
            WriteMode::Replace.sql_parts("users", &columns),
            (
                "REPLACE INTO users (id, `name`) VALUES ".to_owned(),
                String::new()
            )
        );
    }

    #[test]
    fn preserves_binary_and_time_values() {
        let binary = mysql::Column::new(ColumnType::MYSQL_TYPE_BLOB).with_character_set(63);
        assert!(matches!(
            mysql_column(Value::Bytes(b"abc".to_vec()), &binary).unwrap(),
            Column::Bytes(bytes) if bytes == b"abc"
        ));
        let time = mysql::Column::new(ColumnType::MYSQL_TYPE_TIME);
        assert!(matches!(
            mysql_column(Value::Time(true, 1, 2, 3, 4, 500), &time).unwrap(),
            Column::Time(value) if value == "-26:03:04.000500"
        ));
    }
}
