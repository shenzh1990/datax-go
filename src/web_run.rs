use crate::web_meta::{self, CreateTableSchema, TableDetail};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub(crate) struct RunProcess {
    child: Child,
    _parent_pipe: ChildStdin,
    log: Option<JoinHandle<()>>,
}

impl RunProcess {
    pub(crate) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let status = self.child.try_wait()?;
        if status.is_some() {
            self.finish_log();
        }
        Ok(status)
    }

    pub(crate) fn kill(&mut self) -> io::Result<()> {
        self.child.kill()
    }

    pub(crate) fn wait(&mut self) -> io::Result<ExitStatus> {
        let status = self.child.wait()?;
        self.finish_log();
        Ok(status)
    }

    fn finish_log(&mut self) {
        if let Some(log) = self.log.take() {
            let _ = log.join();
        }
    }
}

impl Drop for RunProcess {
    fn drop(&mut self) {
        let _ = self.kill();
        let _ = self.wait();
    }
}

fn spawn(mode: &str, config: &Value, stdout: Stdio) -> Result<(Child, ChildStdin)> {
    let mut child = Command::new(std::env::current_exe()?)
        .arg(mode)
        .stdin(Stdio::piped())
        .stdout(stdout)
        .stderr(Stdio::piped())
        .spawn()
        .context("启动 DataX 进程失败")?;
    let mut input = child.stdin.take().expect("piped stdin");
    let write = serde_json::to_writer(&mut input, config)
        .map_err(io::Error::other)
        .and_then(|()| input.write_all(b"\n"));
    if let Err(error) = write {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error).context("传入 DataX 配置失败");
    }
    Ok((child, input))
}

pub(crate) fn start(job: &Value, path: &Path) -> Result<RunProcess> {
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let log = options.open(path).context("创建执行日志失败")?;
    let (mut child, input) = match spawn("__web-job", job, Stdio::null()) {
        Ok(process) => process,
        Err(error) => {
            let _ = std::fs::remove_file(path);
            return Err(error);
        }
    };
    let stderr = child.stderr.take().expect("piped stderr");
    let passwords = ["reader", "writer"]
        .iter()
        .filter_map(|side| job["job"]["content"][0][side]["parameter"]["password"].as_str())
        .flat_map(password_fragments)
        .collect();
    let log = thread::spawn(move || capture_log(stderr, log, passwords));
    Ok(RunProcess {
        child,
        _parent_pipe: input,
        log: Some(log),
    })
}

fn password_fragments(password: &str) -> Vec<String> {
    let escaped = serde_json::to_string(password).expect("serialize string");
    let mut fragments: Vec<_> = password
        .lines()
        .chain(std::iter::once(&escaped[1..escaped.len() - 1]))
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect();
    fragments.sort_unstable_by_key(|part| std::cmp::Reverse(part.len()));
    fragments
}

fn redact(mut line: String, passwords: &[String]) -> String {
    for password in passwords {
        line = line.replace(password, "[已隐藏]");
    }
    line
}

fn capture_log(stderr: impl Read, mut log: File, passwords: Vec<String>) {
    // shortcut: cap log size for local storage, rotate logs if longer retention is needed.
    const MAX_LOG_BYTES: usize = 512 * 1024;
    const MAX_LINE_BYTES: u64 = 16 * 1024;
    let mut reader = BufReader::new(stderr);
    let mut bytes = Vec::new();
    let mut written = 0;
    let mut skip_line = false;
    while let Ok(count) = reader
        .by_ref()
        .take(MAX_LINE_BYTES)
        .read_until(b'\n', &mut bytes)
    {
        if count == 0 {
            break;
        }
        let continues = count as u64 == MAX_LINE_BYTES && !bytes.ends_with(b"\n");
        if !skip_line && written < MAX_LOG_BYTES {
            let line = if continues {
                "日志行超过长度上限，已省略。\n".to_owned()
            } else {
                redact(String::from_utf8_lossy(&bytes).into_owned(), &passwords)
            };
            if written + line.len() > MAX_LOG_BYTES {
                let _ = log.write_all("日志已达到保存上限。\n".as_bytes());
                written = MAX_LOG_BYTES;
            } else {
                let _ = log.write_all(line.as_bytes());
                written += line.len();
            }
        }
        skip_line = continues;
        bytes.clear();
    }
}

pub(crate) fn test_source(
    kind: &str,
    jdbc_url: &str,
    username: &str,
    password: &str,
) -> Result<()> {
    source_operation::<Value>(kind, jdbc_url, username, password, Value::Null, 512 * 1024)
        .map(|_| ())
}

pub(crate) fn source_tables(
    kind: &str,
    jdbc_url: &str,
    username: &str,
    password: &str,
) -> Result<Vec<TableDetail>> {
    source_operation(
        kind,
        jdbc_url,
        username,
        password,
        json!({"operation": "sync-tables"}),
        web_meta::MAX_DATA_RESPONSE_BYTES,
    )
}

pub(crate) fn source_columns(
    kind: &str,
    jdbc_url: &str,
    username: &str,
    password: &str,
    table: &str,
) -> Result<Vec<String>> {
    source_operation(
        kind,
        jdbc_url,
        username,
        password,
        json!({"operation": "sync-columns", "table": table}),
        512 * 1024,
    )
}

pub(crate) fn read_table_for_create(
    kind: &str,
    jdbc_url: &str,
    username: &str,
    password: &str,
    table: &str,
    columns: &[String],
) -> Result<CreateTableSchema> {
    source_operation(
        kind,
        jdbc_url,
        username,
        password,
        json!({"operation": "read-table-for-create", "table": table, "columns": columns}),
        web_meta::MAX_DATA_RESPONSE_BYTES,
    )
}

pub(crate) fn create_target_table(
    kind: &str,
    jdbc_url: &str,
    username: &str,
    password: &str,
    table: &str,
    schema: &CreateTableSchema,
) -> Result<Value> {
    data_operation(
        kind,
        jdbc_url,
        username,
        password,
        json!({"operation": "create-target-table", "table": table, "schema": schema}),
    )
}

pub(crate) fn data_catalog(
    kind: &str,
    jdbc_url: &str,
    username: &str,
    password: &str,
) -> Result<Value> {
    data_operation(
        kind,
        jdbc_url,
        username,
        password,
        json!({"operation": "catalog"}),
    )
}

pub(crate) fn data_columns(
    kind: &str,
    jdbc_url: &str,
    username: &str,
    password: &str,
    schema: &str,
    name: &str,
) -> Result<Value> {
    let request = json!({"operation": "columns", "schema": schema, "name": name});
    data_operation(kind, jdbc_url, username, password, request)
}

pub(crate) fn data_query(
    kind: &str,
    jdbc_url: &str,
    username: &str,
    password: &str,
    query: &Value,
) -> Result<Value> {
    data_operation(
        kind,
        jdbc_url,
        username,
        password,
        json!({"operation": "query", "query": query}),
    )
}

fn data_operation(
    kind: &str,
    jdbc_url: &str,
    username: &str,
    password: &str,
    request: Value,
) -> Result<Value> {
    source_operation(
        kind,
        jdbc_url,
        username,
        password,
        request,
        crate::web_meta::MAX_DATA_RESPONSE_BYTES,
    )
}

fn source_operation<T: serde::de::DeserializeOwned + Send + 'static>(
    kind: &str,
    jdbc_url: &str,
    username: &str,
    password: &str,
    metadata: Value,
    max_response_bytes: usize,
) -> Result<T> {
    let config = json!({
        "kind": kind,
        "metadata": metadata,
        "parameter": {
            "username": username,
            "password": password,
            "connection": [{ "jdbcUrl": jdbc_url }],
        },
    });
    let (mut child, _input) = spawn("__web-test-source", &config, Stdio::piped())?;
    let stdout = child.stdout.take().expect("piped stdout");
    let output = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout
            .take(max_response_bytes as u64 + 1)
            .read_to_end(&mut bytes)?;
        anyhow::ensure!(bytes.len() <= max_response_bytes, "数据源响应超过大小上限");
        serde_json::from_slice::<T>(&bytes).context("无法读取数据源响应")
    });
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                return output
                    .join()
                    .map_err(|_| anyhow::anyhow!("读取数据源响应失败"))?;
            }
            Ok(Some(_)) => {
                let mut bytes = Vec::new();
                child
                    .stderr
                    .take()
                    .expect("piped stderr")
                    .take(2048)
                    .read_to_end(&mut bytes)?;
                let detail = redact(
                    String::from_utf8_lossy(&bytes).into_owned(),
                    &password_fragments(password),
                );
                bail!("{}", detail.trim());
            }
            Ok(None) if started.elapsed() < Duration::from_secs(8) => {
                thread::sleep(Duration::from_millis(50));
            }
            outcome => {
                let _ = child.kill();
                let _ = child.wait();
                outcome?;
                bail!("数据源请求超过 8 秒");
            }
        }
    }
}

fn read_child_config() -> Result<Value> {
    let mut config = String::new();
    io::stdin().read_line(&mut config)?;
    let config = serde_json::from_str(&config).context("无效的执行配置")?;
    thread::spawn(|| {
        let _ = io::stdin().read(&mut [0; 1]);
        std::process::exit(1);
    });
    Ok(config)
}

pub(crate) fn child_job() -> Result<()> {
    crate::run_job(read_child_config()?)
}

pub(crate) fn child_test_source() -> Result<()> {
    let config = read_child_config()?;
    let kind = match config["kind"].as_str() {
        Some("mysql") => crate::db::DbKind::MySQL,
        Some("postgresql") => crate::db::DbKind::Postgres,
        Some("oracle") => crate::db::DbKind::Oracle,
        _ => bail!("不支持的数据源类型"),
    };
    let outcome = (|| {
        let mut conn = crate::db::connect(kind, &config)?;
        let kind = config["kind"].as_str().unwrap_or_default();
        let metadata = &config["metadata"];
        match metadata["operation"].as_str() {
            Some("sync-tables") => {
                Ok(serde_json::to_value(web_meta::discover_tables(conn.as_mut(), kind)?)?)
            }
            Some("sync-columns") => {
                let table = metadata["table"].as_str().context("缺少表名")?;
                Ok(json!(web_meta::discover_columns(conn.as_mut(), kind, table)?))
            }
            Some("read-table-for-create") => {
                let table = metadata["table"].as_str().context("缺少读取表")?;
                let columns: Vec<String> = serde_json::from_value(metadata["columns"].clone())?;
                let schema = web_meta::read_table_for_create(conn.as_mut(), kind, table, &columns)?;
                Ok(serde_json::to_value(schema)?)
            }
            Some("create-target-table") => {
                let table = metadata["table"].as_str().context("缺少写入表")?;
                let schema = serde_json::from_value(metadata["schema"].clone())?;
                web_meta::create_target_table(conn.as_mut(), kind, table, schema)
            }
            Some(_) => web_meta::data(conn.as_mut(), kind, metadata),
            None => Ok(json!([])),
        }
    })();
    let values = outcome.unwrap_or_else(|error| {
        let mut message = format!("{error:#}");
        let mut end = message.len().min(1800);
        while !message.is_char_boundary(end) {
            end -= 1;
        }
        message.truncate(end);
        eprintln!("{message}");
        std::process::exit(1);
    });
    let bytes = serde_json::to_vec(&values)?;
    if bytes.len() > crate::web_meta::MAX_DATA_RESPONSE_BYTES {
        eprintln!("数据源响应超过大小上限");
        std::process::exit(1);
    }
    io::stdout().lock().write_all(&bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_passwords_with_control_characters() {
        let secrets = password_fragments("长密码\nsecond\"half");
        assert_eq!(redact("user 长密码".into(), &secrets), "user [已隐藏]");
        assert_eq!(
            redact(r#"long 长密码\nsecond\"half"#.into(), &secrets),
            "long [已隐藏]",
        );
    }
}
