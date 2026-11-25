mod mysql;
mod oracle;
mod postgres;

use crate::record::Record;
use anyhow::{Context, Result, ensure};
use serde_json::Value;

#[derive(Clone, Copy)]
pub enum DbKind {
    MySQL,
    Postgres,
    Oracle,
}

pub trait Conn: Send {
    fn execute(&mut self, sql: &str) -> Result<()>;
    fn begin_read_only(&mut self) -> Result<()> {
        anyhow::bail!("此数据源不支持只读事务")
    }
    fn query(&mut self, sql: &str) -> Result<Vec<Record>>;
    fn read_rows(&mut self, sql: &str, visit: &mut dyn FnMut(Record) -> Result<()>) -> Result<()> {
        for row in self.query(sql)? {
            visit(row)?;
        }
        Ok(())
    }
    fn insert_batch(
        &mut self,
        table: &str,
        columns: &[String],
        records: &[Record],
    ) -> Result<usize>;
}

pub fn connect(kind: DbKind, cfg: &Value) -> Result<Box<dyn Conn>> {
    match kind {
        DbKind::MySQL => mysql::connect(cfg),
        DbKind::Postgres => postgres::connect(cfg),
        DbKind::Oracle => oracle::connect(cfg),
    }
}

pub fn validate(kind: DbKind, cfg: &Value) -> Result<()> {
    let url = jdbc_url(cfg)?;
    match kind {
        DbKind::MySQL => {
            parse_jdbc_url(url, "jdbc:mysql://", 3306)?;
            if cfg["name"] == "mysqlwriter" {
                mysql::validate_writer(cfg)?;
            }
        }
        DbKind::Postgres => {
            parse_jdbc_url(url, "jdbc:postgresql://", 5432)?;
        }
        DbKind::Oracle => {
            parse_oracle_connect_string(url)?;
        }
    }
    Ok(())
}

fn jdbc_url(cfg: &Value) -> Result<&str> {
    let urls = &cfg["parameter"]["connection"][0]["jdbcUrl"];
    let url = if let Some(urls) = urls.as_array() {
        ensure!(urls.len() == 1, "Expected exactly one jdbcUrl");
        urls[0].as_str()
    } else {
        urls.as_str()
    };
    url.filter(|url| !url.is_empty()).context("Missing jdbcUrl")
}

fn parse_jdbc_url<'a>(
    url: &'a str,
    prefix: &str,
    default_port: u16,
) -> Result<(&'a str, u16, &'a str)> {
    let (address, database) = url
        .strip_prefix(prefix)
        .and_then(|rest| rest.split_once('/'))
        .context("Expected JDBC URL with a host and database name")?;
    ensure!(
        !database.is_empty() && !database.contains(['/', '?', '#']),
        "Expected one database name without JDBC URL options"
    );
    let (host, port) = parse_address(address, default_port)?;
    Ok((host, port, database))
}

fn parse_address(address: &str, default_port: u16) -> Result<(&str, u16)> {
    let (host, port) = if let Some(ipv6) = address.strip_prefix('[') {
        let (host, suffix) = ipv6
            .split_once(']')
            .context("Missing closing IPv6 bracket")?;
        host.parse::<std::net::Ipv6Addr>()
            .context("Invalid IPv6 host")?;
        let port = if suffix.is_empty() {
            None
        } else {
            Some(
                suffix
                    .strip_prefix(':')
                    .context("Invalid host port separator")?,
            )
        };
        (host, port)
    } else {
        let (host, port) = address
            .split_once(':')
            .map_or((address, None), |(host, port)| (host, Some(port)));
        ensure!(
            !host.is_empty()
                && host
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b".-_".contains(&c)),
            "Invalid JDBC host"
        );
        (host, port)
    };
    let port = port
        .map(str::parse)
        .transpose()
        .context("Invalid JDBC port")?
        .unwrap_or(default_port);
    ensure!(port != 0, "Invalid JDBC port");
    Ok((host, port))
}

fn parse_oracle_connect_string(url: &str) -> Result<String> {
    let address = url
        .strip_prefix("jdbc:oracle:thin:@")
        .context("Expected Oracle thin JDBC URL")?;
    let (address, name, key) = if let Some((address, service)) = address
        .strip_prefix("//")
        .unwrap_or(address)
        .split_once('/')
    {
        (address, service, "SERVICE_NAME")
    } else {
        let (address, sid) = address
            .rsplit_once(':')
            .context("Expected Oracle service name or SID")?;
        (address, sid, "SID")
    };
    ensure!(
        !name.is_empty()
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b".-_$#".contains(&c)),
        "Invalid Oracle service name or SID"
    );
    let (host, port) = parse_address(address, 1521)?;
    Ok(format!(
        "(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST={host})(PORT={port}))(CONNECT_DATA=({key}={name})))"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_scalar_and_single_element_jdbc_urls() {
        let url = "jdbc:mysql://localhost/db";
        for urls in [json!(url), json!([url])] {
            let cfg = json!({"parameter": {"connection": [{"jdbcUrl": urls}]}});
            assert_eq!(jdbc_url(&cfg).unwrap(), url);
        }
        let cfg = json!({"parameter": {"connection": [{"jdbcUrl": [url, url]}]}});
        assert!(jdbc_url(&cfg).is_err());
    }

    #[test]
    fn parses_database_addresses() {
        assert_eq!(
            parse_jdbc_url("jdbc:mysql://localhost/test", "jdbc:mysql://", 3306).unwrap(),
            ("localhost", 3306, "test")
        );
        assert_eq!(
            parse_jdbc_url(
                "jdbc:postgresql://[::1]:15432/test",
                "jdbc:postgresql://",
                5432
            )
            .unwrap(),
            ("::1", 15432, "test")
        );
        assert!(parse_jdbc_url("jdbc:mysql://localhost:bad/test", "jdbc:mysql://", 3306).is_err());
        assert!(parse_jdbc_url("jdbc:mysql://localhost/test", "jdbc:postgresql://", 5432).is_err());
    }

    #[test]
    fn parses_oracle_services_and_sids() {
        let service =
            parse_oracle_connect_string("jdbc:oracle:thin:@//localhost/FREEPDB1").unwrap();
        assert_eq!(
            service,
            "(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=localhost)(PORT=1521))(CONNECT_DATA=(SERVICE_NAME=FREEPDB1)))"
        );
        let sid = parse_oracle_connect_string("jdbc:oracle:thin:@localhost:1522:XE").unwrap();
        assert_eq!(
            sid,
            "(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=localhost)(PORT=1522))(CONNECT_DATA=(SID=XE)))"
        );
        assert!(parse_oracle_connect_string("jdbc:oracle:thin:@//localhost/").is_err());
    }
}
