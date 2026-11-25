// PostgreSQL connector
use crate::db::Conn;
use crate::record::{Column, Record};
use anyhow::{Context, Result, ensure};
use bytes::BytesMut;
use postgres::error::SqlState;
use postgres::types::{Format, IsNull, Kind, ToSql, Type};
use postgres::{Client, Config, NoTls, SimpleQueryMessage, Statement};

pub struct PgConn {
    client: Client,
    read_only: bool,
}

impl Conn for PgConn {
    fn execute(&mut self, sql: &str) -> Result<()> {
        self.client.batch_execute(sql)?;
        Ok(())
    }

    fn begin_read_only(&mut self) -> Result<()> {
        self.client
            .batch_execute("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")?;
        self.read_only = true;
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
        const FETCH_SIZE: usize = 1024;
        if self.read_only {
            let statement = self.client.prepare(sql)?;
            self.client
                .batch_execute(&format!("DECLARE datax_reader NO SCROLL CURSOR FOR {sql}"))?;
            loop {
                let rows = visit_rows(
                    self.client
                        .simple_query("FETCH FORWARD 8 FROM datax_reader")?,
                    Some(&statement),
                    visit,
                )?;
                if rows < 8 {
                    break;
                }
            }
            self.client.batch_execute("CLOSE datax_reader")?;
            return Ok(());
        }
        let statement = match self.client.prepare(sql) {
            Ok(statement) => Some(statement),
            Err(err) if err.code() == Some(&SqlState::SYNTAX_ERROR) => None,
            Err(err) => return Err(err.into()),
        };
        if let Some(statement) = &statement {
            // Fetch bounded batches while retaining PostgreSQL's text representations.
            let mut tx = self.client.transaction()?;
            match tx.batch_execute(&format!("DECLARE datax_reader NO SCROLL CURSOR FOR {sql}")) {
                Ok(()) => {
                    let fetch = format!("FETCH FORWARD {FETCH_SIZE} FROM datax_reader");
                    loop {
                        let rows = visit_rows(tx.simple_query(&fetch)?, Some(statement), visit)?;
                        if rows < FETCH_SIZE {
                            break;
                        }
                    }
                    tx.commit()?;
                    return Ok(());
                }
                Err(err) if err.code() == Some(&SqlState::SYNTAX_ERROR) => tx.rollback()?,
                Err(err) => return Err(err.into()),
            }
        }

        // shortcut: buffer SQL unsupported by cursors, use a streaming simple-query API when available.
        visit_rows(self.client.simple_query(sql)?, statement.as_ref(), visit)?;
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

        let width = columns.len();
        ensure!(
            (1..=65535).contains(&width),
            "Invalid PostgreSQL writer column count"
        );
        let prefix = format!("INSERT INTO {table} ({}) VALUES ", columns.join(", "));
        let insert_sql = |rows| {
            let placeholders: Vec<_> = (0..rows)
                .map(|row| {
                    let parameters: Vec<_> = (1..=width)
                        .map(|column| format!("${}", row * width + column))
                        .collect();
                    format!("({})", parameters.join(", "))
                })
                .collect();
            format!("{prefix}{}", placeholders.join(", "))
        };
        let single_sql = insert_sql(1);
        let mut inserted = 0;
        for chunk in records.chunks((65535 / width).min(1000)) {
            let params: Vec<_> = chunk
                .iter()
                .flat_map(|record| record.columns.iter().map(PgParameter))
                .collect();
            let param_refs: Vec<_> = params
                .iter()
                .map(|param| param as &(dyn ToSql + Sync))
                .collect();
            match self.client.execute(&insert_sql(chunk.len()), &param_refs) {
                Ok(count) => inserted += count as usize,
                Err(err) if is_row_error(&err) => {
                    for row_params in param_refs.chunks_exact(width) {
                        match self.client.execute(&single_sql, row_params) {
                            Ok(count) => inserted += count as usize,
                            Err(err) if is_row_error(&err) => eprintln!("Dirty record: {err}"),
                            Err(err) => return Err(err.into()),
                        };
                    }
                }
                Err(err) => return Err(err.into()),
            }
        }

        Ok(inserted)
    }
}

fn visit_rows(
    messages: Vec<SimpleQueryMessage>,
    statement: Option<&Statement>,
    visit: &mut dyn FnMut(Record) -> Result<()>,
) -> Result<usize> {
    let mut count = 0;
    for msg in messages {
        if let (SimpleQueryMessage::RowDescription(actual), Some(statement)) = (&msg, statement) {
            let expected_names = statement.columns().iter().map(|column| column.name());
            ensure!(
                expected_names.eq(actual.iter().map(|column| column.name())),
                "PostgreSQL reader columns changed while preparing the query"
            );
        }
        if let SimpleQueryMessage::Row(row) = msg {
            let mut columns = Vec::with_capacity(row.len());
            for idx in 0..row.len() {
                let column = match row.try_get(idx)? {
                    None => Column::Null,
                    Some(value) => match statement {
                        Some(statement) => read_column(statement.columns()[idx].type_(), value)?,
                        None => Column::String(value.to_owned()),
                    },
                };
                columns.push(column);
            }
            visit(Record::new(columns))?;
            count += 1;
        }
    }
    Ok(count)
}

fn is_row_error(err: &postgres::Error) -> bool {
    err.code()
        .is_some_and(|code| matches!(code.code().get(..2), Some("22" | "23")))
}

#[derive(Debug)]
struct PgParameter<'a>(&'a Column);

impl ToSql for PgParameter<'_> {
    fn to_sql(
        &self,
        _: &Type,
        out: &mut BytesMut,
    ) -> std::result::Result<IsNull, Box<dyn std::error::Error + Send + Sync>> {
        match self.0 {
            Column::Null => return Ok(IsNull::Yes),
            Column::Bytes(bytes) => {
                out.extend_from_slice(b"\\x");
                out.extend_from_slice(hex_encode(bytes).as_bytes());
            }
            Column::Decimal(value)
            | Column::String(value)
            | Column::Date(value)
            | Column::Time(value)
            | Column::DateTime(value) => out.extend_from_slice(value.as_bytes()),
            value => out.extend_from_slice(value.as_string().as_bytes()),
        }
        Ok(IsNull::No)
    }

    fn accepts(_: &Type) -> bool {
        true
    }

    fn encode_format(&self, _: &Type) -> Format {
        Format::Text
    }

    postgres::types::to_sql_checked!();
}

fn read_column(mut kind: &Type, value: &str) -> Result<Column> {
    while let Kind::Domain(base) = kind.kind() {
        kind = base;
    }
    Ok(match *kind {
        Type::BOOL => Column::Bool(value == "t"),
        Type::INT2 | Type::INT4 | Type::INT8 => Column::Long(value.parse()?),
        Type::FLOAT4 | Type::FLOAT8 => Column::Double(value.parse()?),
        Type::NUMERIC => Column::Decimal(value.to_owned()),
        Type::DATE => Column::Date(value.to_owned()),
        Type::TIME | Type::TIMETZ => Column::Time(value.to_owned()),
        Type::TIMESTAMP | Type::TIMESTAMPTZ => Column::DateTime(value.to_owned()),
        Type::BYTEA => Column::Bytes(decode_bytea(value)?),
        _ => Column::String(value.to_owned()),
    })
}

fn decode_bytea(value: &str) -> Result<Vec<u8>> {
    if let Some(hex) = value.strip_prefix("\\x") {
        ensure!(hex.len() % 2 == 0, "Invalid PostgreSQL bytea hex length");
        return hex
            .as_bytes()
            .chunks_exact(2)
            .map(|pair| Ok(u8::from_str_radix(std::str::from_utf8(pair)?, 16)?))
            .collect();
    }

    let mut bytes = value.bytes();
    let mut decoded = Vec::with_capacity(value.len());
    while let Some(byte) = bytes.next() {
        if byte != b'\\' {
            decoded.push(byte);
            continue;
        }
        let escaped = bytes.next().context("Incomplete PostgreSQL bytea escape")?;
        if escaped == b'\\' {
            decoded.push(escaped);
            continue;
        }
        let mut octal = [escaped; 3];
        for digit in &mut octal[1..] {
            *digit = bytes.next().context("Incomplete PostgreSQL bytea escape")?;
        }
        decoded.push(u8::from_str_radix(std::str::from_utf8(&octal)?, 8)?);
    }
    Ok(decoded)
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

pub fn connect(cfg: &serde_json::Value) -> Result<Box<dyn Conn>> {
    let url = crate::db::jdbc_url(cfg)?;
    let username = cfg["parameter"]["username"].as_str().unwrap_or("");
    let password = cfg["parameter"]["password"].as_str().unwrap_or("");
    let (host, port, database) = crate::db::parse_jdbc_url(url, "jdbc:postgresql://", 5432)?;
    let client = Config::new()
        .host(host)
        .port(port)
        .dbname(database)
        .user(username)
        .password(password)
        .connect(NoTls)?;
    Ok(Box::new(PgConn {
        client,
        read_only: false,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_postgres_text_decimal_and_binary_data() {
        assert!(matches!(read_column(&Type::TEXT, "001"), Ok(Column::String(s)) if s == "001"));
        assert!(matches!(read_column(&Type::TEXT, "t"), Ok(Column::String(s)) if s == "t"));
        assert!(matches!(
            read_column(&Type::BOOL, "t"),
            Ok(Column::Bool(true))
        ));
        assert!(
            matches!(read_column(&Type::NUMERIC, "123456789123456789.01"), Ok(Column::Decimal(s)) if s == "123456789123456789.01")
        );
        for value in [r"\x005c41ff", r"\000\\A\377"] {
            assert!(
                matches!(read_column(&Type::BYTEA, value), Ok(Column::Bytes(bytes)) if bytes == [0, b'\\', b'A', 255])
            );
        }
    }

    #[test]
    fn binds_postgres_values_in_text_format_and_keeps_null() {
        let mut encoded = BytesMut::new();
        let null = PgParameter(&Column::Null);
        assert!(matches!(
            null.to_sql_checked(&Type::INT4, &mut encoded).unwrap(),
            IsNull::Yes
        ));
        assert!(encoded.is_empty());

        let integer = PgParameter(&Column::Long(42));
        assert!(matches!(integer.encode_format(&Type::INT4), Format::Text));
        assert!(matches!(
            integer.to_sql_checked(&Type::INT4, &mut encoded).unwrap(),
            IsNull::No
        ));
        assert_eq!(&encoded[..], b"42");
    }
}
