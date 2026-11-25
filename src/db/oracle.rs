use crate::db::{Conn, jdbc_url, parse_oracle_connect_string};
use crate::record::{Column, Record};
use anyhow::Result;
use oracle::sql_type::{OracleType, Timestamp, ToSql};
use oracle::{Connection, ErrorKind, SqlValue};

pub struct OracleConn {
    conn: Connection,
}

impl Conn for OracleConn {
    fn execute(&mut self, sql: &str) -> Result<()> {
        self.conn.execute(sql, &[])?;
        self.conn.commit()?;
        Ok(())
    }

    fn begin_read_only(&mut self) -> Result<()> {
        self.conn.execute("SET TRANSACTION READ ONLY", &[])?;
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
        for row in self.conn.query(sql, &[])? {
            let row = row?;
            let mut columns = Vec::with_capacity(row.column_info().len());

            for (idx, info) in row.column_info().iter().enumerate() {
                let column = match info.oracle_type() {
                    OracleType::Number(..) | OracleType::Float(_) => {
                        row.get::<_, Option<String>>(idx)?.map(|value| {
                            value
                                .parse::<i64>()
                                .map(Column::Long)
                                .unwrap_or_else(|_| Column::Decimal(value))
                        })
                    }
                    OracleType::BinaryFloat | OracleType::BinaryDouble => {
                        row.get::<_, Option<f64>>(idx)?.map(Column::Double)
                    }
                    OracleType::Date
                    | OracleType::Timestamp(_)
                    | OracleType::TimestampTZ(_)
                    | OracleType::TimestampLTZ(_) => {
                        row.get::<_, Option<String>>(idx)?.map(Column::DateTime)
                    }
                    OracleType::Raw(_) | OracleType::LongRaw | OracleType::BLOB => {
                        row.get::<_, Option<Vec<u8>>>(idx)?.map(Column::Bytes)
                    }
                    OracleType::Boolean => row.get::<_, Option<bool>>(idx)?.map(Column::Bool),
                    _ => row.get::<_, Option<String>>(idx)?.map(Column::String),
                };
                columns.push(column.unwrap_or(Column::Null));
            }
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
        if records.is_empty() {
            return Ok(0);
        }

        let placeholders: Vec<_> = (1..=columns.len()).map(|i| format!(":{i}")).collect();
        let sql = format!(
            "INSERT INTO {table} ({}) VALUES ({})",
            columns.join(", "),
            placeholders.join(", ")
        );
        let mut stmt = self.conn.statement(&sql).build()?;
        let mut inserted = 0;

        for record in records {
            if record.columns.len() != columns.len() {
                eprintln!(
                    "Dirty record: expected {} columns, got {}",
                    columns.len(),
                    record.columns.len()
                );
                continue;
            }
            let params: Vec<_> = record
                .columns
                .iter()
                .map(|column| column as &dyn ToSql)
                .collect();
            match stmt.execute(&params) {
                Ok(()) => inserted += 1,
                Err(error) if is_dirty_error(error.kind(), error.db_error().map(|e| e.code())) => {
                    eprintln!("Dirty record: {error}");
                }
                Err(error) => {
                    if let Err(rollback_error) = self.conn.rollback() {
                        eprintln!("Oracle rollback failed: {rollback_error}");
                    }
                    return Err(error.into());
                }
            }
        }

        self.conn.commit()?;
        Ok(inserted)
    }
}

fn is_dirty_error(kind: ErrorKind, code: Option<i32>) -> bool {
    matches!(kind, ErrorKind::ParseError | ErrorKind::OutOfRange)
        || matches!(
            code,
            Some(
                1 | 1400
                    | 1401
                    | 1438
                    | 1722
                    | 1830
                    | 1839
                    | 1841
                    | 1843
                    | 1847
                    | 1858
                    | 1861
                    | 2290..=2292 | 12899
            )
        )
}

impl ToSql for Column {
    fn oratype(&self, conn: &Connection) -> oracle::Result<OracleType> {
        match self {
            Column::Null => Ok(OracleType::Varchar2(1)),
            Column::Long(_) | Column::Decimal(_) | Column::Bool(_) => Ok(OracleType::Number(0, 0)),
            Column::Double(_) => Ok(OracleType::BinaryDouble),
            Column::Date(_) => Ok(OracleType::Timestamp(0)),
            Column::DateTime(value) => {
                let timestamp = value.parse::<Timestamp>()?;
                if timestamp.with_tz() {
                    Ok(OracleType::TimestampTZ(9))
                } else {
                    Ok(OracleType::Timestamp(9))
                }
            }
            Column::String(value) | Column::Time(value) => value.oratype(conn),
            Column::Bytes(value) => value.oratype(conn),
        }
    }

    fn to_sql(&self, value: &mut SqlValue) -> oracle::Result<()> {
        match self {
            Column::Null => value.set_null(),
            Column::Long(n) => value.set(n),
            Column::Double(n) => value.set(n),
            Column::Bool(b) => value.set(&i64::from(*b)),
            Column::Decimal(s)
            | Column::String(s)
            | Column::Date(s)
            | Column::Time(s)
            | Column::DateTime(s) => value.set(s),
            Column::Bytes(bytes) => value.set(bytes),
        }
    }
}

pub fn connect(cfg: &serde_json::Value) -> Result<Box<dyn Conn>> {
    let connect_string = parse_oracle_connect_string(jdbc_url(cfg)?)?;
    let username = cfg["parameter"]["username"].as_str().unwrap_or("");
    let password = cfg["parameter"]["password"].as_str().unwrap_or("");
    let conn = Connection::connect(username, password, &connect_string)?;
    Ok(Box::new(OracleConn { conn }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_dirty_rows_from_connection_failures() {
        assert!(is_dirty_error(ErrorKind::ParseError, None));
        assert!(is_dirty_error(ErrorKind::OciError, Some(1)));
        assert!(is_dirty_error(ErrorKind::OciError, Some(12899)));
        assert!(!is_dirty_error(ErrorKind::OciError, Some(3113)));
        assert!(!is_dirty_error(ErrorKind::DpiError, None));
    }
}
