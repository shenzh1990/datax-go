# 数据中台

数据中台是用 Rust 编写的关系数据库批量同步工具。支持 PostgreSQL、MySQL 和 Oracle 互相读写，可以通过 Web 控制台配置、调度和查看作业，也可以在命令行直接执行 DataX 格式的作业 JSON。

## 快速开始

### 环境要求

- Rust 1.85 或更新版本，以及用于编译 Oracle 驱动的 C 编译器。
- 能连接源库和目标库的数据库账户。源库需要查询权限，目标库需要对应写入权限。请先建好目标表。
- 使用 Oracle 时，运行环境需要与程序架构匹配的 Oracle Instant Client，并且系统能加载其动态库。

Web 前端随 Rust 二进制一起构建。启动控制台后，由控制台启动同一二进制的子进程执行作业。

### 启动 Web 控制台

在项目目录运行以下命令，打开 [本地控制台](http://127.0.0.1:8787/)。

```bash
cargo run --locked -- serve
```

首次打开控制台时，创建管理员账号并设置 12–128 个字符的密码。已有同步任务的存储目录在升级后也会提示创建管理员，原有数据源、任务和执行记录可在登录后查看。

发布构建或自定义端口、存储目录时使用以下命令。第二条命令启动后访问 `http://127.0.0.1:8788/`，相对存储路径以启动时的工作目录为准。

```bash
cargo build --release --locked
./target/release/datax serve --port 8788 --data-dir .datax-web
./target/release/datax serve --help
```

### 创建第一个同步作业

1. 在 **数据源** 中添加源库和目标库，先测试连接再保存。同一个数据源也可以用于同步库内两张不同的表。
2. 在 **同步任务** 中选择读取端和写入端，填写或加载表与字段。字段按列表位置对应，例如源端 `id, name` 对应目标端 `user_id, display_name`。也可以填写源库查询 SQL，并按查询结果列顺序填写目标列。
   读取模式为表时，可以点击写入端的 **立即按读取表建表**。留空目标表名会使用读取表的名称。快捷建表复制所选字段的名称、兼容类型和可空设置，并自动填入目标表和字段映射。主键、索引和默认值需单独配置。
3. 预览 JSON 后保存，点击 **运行**。预览和复制的 JSON 会省略连接密码，复制到命令行使用时需补上密码字段。
4. 在 **执行记录** 查看日志、同步行数和结果，也可以停止正在运行的作业。**运行概览** 展示近期执行趋势和成功率。

## 用户与权限

登录后，在左侧 **系统管理** 中配置账号和授权。

1. 在 **机构管理** 建立机构及其上下级关系。删除机构前，先迁移关联用户和应用，并处理下级机构。
2. 在 **角色管理** 创建角色，在 **权限管理** 为角色分配查看、管理、执行或停止等权限。
3. 在 **用户管理** 创建账号，设置所属机构和一个或多个角色。可停用账号、重置密码或调整角色。角色的权限合并生效，系统至少保留一个启用的内置管理员。

**权限管理**可查看内置权限，并新建、编辑和删除自定义权限。自定义权限将已有功能权限组合成一个可分配给角色的权限项，例如将“查看数据源”和“浏览数据”组合为“数据巡检”。权限标识创建后固定，编辑组合后，持有该权限的角色会立即使用新配置。删除自定义权限前，先从角色中撤销该权限。内置权限由系统维护。

服务端按当前角色权限校验控制台请求。机构记录用户和应用的归属，控制台授权按模块和操作分配，应用调用权限按接口分配。管理同步任务的权限允许配置使用已保存数据库凭据的 SQL 和运行计划，手动运行需要单独的执行权限。查看运行概览可看到统计和最近执行摘要，打开日志需要执行记录查看权限。

浏览器登录最长有效 12 小时，服务重启后需重新登录。退出会撤销当前会话，停用账号、重置密码或变更用户名会撤销该账号的全部会话。

## 元数据管理

从 **运行概览 → 工作入口** 或左侧 **数据服务 → 标准数据集** 进入标准列表。点击 **新建标准数据集** 可填写编码、名称、说明和字段定义。点击 **从数据源提取** 可从已接入的数据源选择表或视图，将字段名、类型、是否可空和可读取的列注释带入表单，调整后保存。在 **数据浏览** 选择对象后，可直接将其设为标准。已保存的标准是独立的结构快照。

在 **标准数据集** 的 **字段映射** 中为来源数据集关联标准，先自动匹配同名字段，再手动确认或修改。自动匹配也会识别大小写、空格、下划线和连字符的差异，存在多个候选时留给手动选择。来源字段与标准字段一对一映射，并校验数据类型和可空约束。

在 **数据浏览** 的查询表单选择已关联的标准后，查询结果会按标准字段名和顺序返回。未映射的可空字段返回 `NULL`。保存映射和查询均需相应权限，标准结构或来源字段变更时需重新核对映射。

## 数据浏览与查询接口

在 **数据浏览** 选择已保存的数据源，可按名称和类型查找表、视图，查看字段类型和是否允许空值，选择返回字段并对数据做等值筛选、排序和分页。查询只读，每页最多 200 行。连续分页时，使用值唯一的排序字段可减少行顺序变化。

Oracle 的数据浏览和查询接口需要 Oracle Database 12c 或更新版本。

在 **数据服务 → 接口管理** 新建查询接口，选择数据源、表或视图、返回字段、可筛选字段、默认排序和每页行数上限，填写自定义路径并启用。需要联表、聚合或预先限制行时，可以发布数据库视图。发布和编辑接口需要 **浏览数据** 与 **管理接口** 权限。

在 **系统管理 → 机构管理 → 应用管理** 创建应用，选择所属机构并勾选该应用可调用的接口。在 **接口管理** 可查看每个接口的授权应用。创建应用、轮换密钥和分配接口同时需要 **管理应用** 和 **授权应用接口** 权限。

应用凭据由 `Client ID` 和 `Client Secret` 组成。密钥明文只在创建和轮换时显示。应用停用期间暂停访问，删除应用或轮换密钥后原凭据失效。移除某个接口授权只撤销该应用对该接口的访问。

已使用旧版接口令牌的调用方可先迁移到应用凭据，再在接口管理中永久停用旧令牌。新建接口使用应用凭据。

例如，路径为 `inventory`、允许按 `warehouse` 筛选的接口可以这样调用。`CLIENT_ID` 和 `CLIENT_SECRET` 为调用方环境变量。

```bash
curl --get 'http://127.0.0.1:8787/open/v1/inventory' \
  --header "Authorization: Bearer ${CLIENT_ID}.${CLIENT_SECRET}" \
  --data-urlencode 'filter.warehouse=杭州' \
  --data-urlencode 'limit=20' \
  --data-urlencode 'offset=0'
```

响应的 `columns` 是返回字段名，`rows` 中每行按相同顺序排列。响应还包含 `hasMore`、`limit` 和 `offset`。筛选参数用 `filter.<字段名>`，所有条件同时生效。空值以 JSON `null` 返回。高精度小数和超出 JavaScript 安全整数范围的值以字符串返回，二进制字段用 `0x` 开头的十六进制字符串表示。

远程应用调用时，在 HTTPS 反向代理中仅转发 `/open/v1/`，并保留 `Authorization` 请求头。下例适用于控制台和 Nginx 在同一主机、控制台使用默认端口的 HTTPS 站点。用于发布的数据库账号宜只授予所需表和视图的读取权限。

```nginx
location ^~ /open/v1/ {
    proxy_pass http://127.0.0.1:8787;
    proxy_set_header Host 127.0.0.1:8787;
    proxy_set_header Authorization $http_authorization;
    proxy_set_header Cookie "";
    proxy_cache off;
}
```

## 数据库支持

| 数据库 | Reader | Writer | JDBC URL 示例 | 写入方式 |
| --- | --- | --- | --- | --- |
| PostgreSQL | `postgresqlreader` | `postgresqlwriter` | `jdbc:postgresql://localhost:5432/datax_demo` | `INSERT` |
| MySQL | `mysqlreader` | `mysqlwriter` | `jdbc:mysql://localhost:3306/datax_demo` | `insert`、`update`、`replace` |
| Oracle | `oraclereader` | `oraclewriter` | `jdbc:oracle:thin:@//localhost:1521/FREEPDB1` 或 `jdbc:oracle:thin:@localhost:1521:XE` | `INSERT` |

每个 `connection` 项的 `jdbcUrl` 可以写成字符串或仅含一个地址的数组。MySQL 和 PostgreSQL 使用普通 TCP，JDBC URL 当前只接受单个数据库地址，暂不支持 URL 查询参数或地址故障转移。

MySQL 的 `writeMode` 默认是 `insert`。`update` 在主键或唯一键冲突时更新配置中列出的字段，`replace` 会删除冲突行再插入。MySQL 目标表应使用 InnoDB 等事务型存储引擎。

## 命令行运行

仓库提供 [PostgreSQL → PostgreSQL](examples/pg-to-pg.json) 和 [MySQL → PostgreSQL](examples/mysql-to-pg.json) 两个示例。复制其中一个并修改地址、账号、密码、表和字段，再执行。

```bash
./target/release/datax job.json
```

`-p` 接收一个包含多个 `-Dkey=value` 的参数，在解析 JSON 前替换作业文件中的 `${key}`。参数值按空白分隔，适合传入不带空格的库名和表名。

```bash
./target/release/datax job.json -p "-Ddb=datax_demo -Dsource_table=datax_source_users"
```

### 最小 PostgreSQL 示例

在测试库 `datax_demo` 中创建两张表。以下 SQL 在空白测试环境中执行一次。

```sql
CREATE TABLE public.datax_source_users (id bigint PRIMARY KEY, name text);
CREATE TABLE public.datax_target_users (user_id bigint PRIMARY KEY, display_name text);
INSERT INTO public.datax_source_users (id, name) VALUES (1, '张三'), (2, '李四');
```

将作业保存为 `job.json`，填入实际账号和密码。用上一节的 `-p` 命令运行，或先把 `${db}` 和 `${source_table}` 替换为实际值，再直接运行。

```json
{
  "job": {
    "setting": {
      "speed": { "channel": 1 },
      "errorLimit": { "record": 0 }
    },
    "content": [{
      "reader": {
        "name": "postgresqlreader",
        "parameter": {
          "username": "postgres",
          "password": "your_password",
          "column": ["id", "name"],
          "connection": [{
            "jdbcUrl": ["jdbc:postgresql://localhost:5432/${db}"],
            "table": ["public.${source_table}"]
          }]
        }
      },
      "writer": {
        "name": "postgresqlwriter",
        "parameter": {
          "username": "postgres",
          "password": "your_password",
          "column": ["user_id", "display_name"],
          "connection": [{
            "jdbcUrl": "jdbc:postgresql://localhost:5432/${db}",
            "table": ["public.datax_target_users"]
          }]
        }
      }
    }]
  }
}
```

执行结果可用 `SELECT user_id, display_name FROM public.datax_target_users ORDER BY user_id;` 核对，预期为两行。再次执行同一作业会遇到主键冲突。

## 作业配置

`job.content` 包含一组 Reader 和 Writer。命令行 JSON 在这组配置中支持多连接和多表。Web 表单每个作业配置一组源端和目标端，支持以下配置中的表或单条查询、字段、切分、写入钩子和脏数据条数。多表、转换器和记录或字节限速可通过命令行配置。

| 配置 | 行为 |
| --- | --- |
| `reader.parameter.column` | 源字段按查询顺序排列。目标 `writer.parameter.column` 必须显式列出，数量与读取结果一致。 |
| `reader.parameter.where` | 表模式下的筛选条件，填写表达式，例如 `id >= 1000`。 |
| `reader.parameter.connection[].querySql` | SQL 字符串数组，每条查询产生一个读取任务。它优先于同一连接的 `table`、`column`、`where` 和 `splitPk`。兼容 `reader.parameter.querySql` 字符串写法。 |
| `reader.parameter.splitPk` | 表模式下按单个字段拆分。整数按范围切分，文本按数据库哈希切分，可能使各分片分别扫描源表。并发读取使用独立连接。 |
| `job.setting.speed` | `channel` 是作业并发上限，默认 `1`。`record` 和 `byte` 分别按转换后送往写入端的记录数/秒、字节数/秒限速。 |
| `reader.parameter.preSql` | 每个源连接配置在读取前执行一次。并发任务使用各自的连接，会话级设置只对执行该 SQL 的连接生效。 |
| `writer.parameter.preSql` 和 `postSql` | 每个配置的目标表执行一次，支持把 `@table` 替换为目标表名。`postSql` 在传输成功并通过脏数据检查后执行。 |
| `job.setting.errorLimit` | `record` 设定允许的脏数据条数，在传输中检查。也可以单独用 `percentage` 设置比例，`0.02` 表示允许 2%，分母为读取的总记录数，结束时检查。两者同时设置时以 `record` 为准。 |

配置一个目标表时，所有读取任务写入该表。配置多个目标表时，优先按生成任务的顺序一一配对。若目标表数量与任务数不同，则按源表或自定义查询的顺序配对，数量必须一致。

普通查询采用分批读取和写入。PostgreSQL 中无法使用游标处理的部分查询会回退到缓冲读取。同步失败、超过脏数据上限或手动停止后，已提交的批次仍保留。

### 数据转换

将 `transformer` 放在 `job.content[0]` 中，与 `reader` 和 `writer` 同级。按顺序处理每条记录，`columnIndex` 从 `0` 开始。

例如，以下配置会过滤第二列以 `test` 开头的行。

```json
{
  "transformer": [
    { "name": "dx_filter", "parameter": { "columnIndex": 1, "code": "like", "value": "^test" } }
  ]
}
```

| 转换器 | 参数和行为 |
| --- | --- |
| `dx_substr` | `startIndex`、`length`，截取字符串。 |
| `dx_pad` | `length`、`padString`、`padType`，左填充用 `l`，右填充用 `r`。 |
| `dx_replace` | `startIndex`、`length`、`replaceString`，替换指定范围。 |
| `dx_filter` | `code`、`value`，满足条件的整行会被过滤。`like`、`not like` 使用正则，`=`、`!=` 比较字符串。 |
| `dx_digest` | `algorithm` 支持 `md5`、`sha1`、`sha256`，`case` 支持 `lower`、`upper`。 |

字符串截取、替换和截短使用 UTF-8 字节边界。用于中文等多字节文本时，索引必须落在字符边界上，否则作业可能失败。

## 调度与本地数据

- 控制台同一时间运行一个作业，表模式可在作业内配置切分字段和 1–32 个通道。到期作业等当前作业结束后再执行。
- 运行计划按固定分钟间隔重复执行同一查询。服务重启后，每个已到期的作业会在空闲时执行一次，并按实际启动时间重新计算下次执行。暂停计划只停止后续调度。
- 控制台仅监听 `127.0.0.1`。默认存储目录是 `.datax-web/`，其中 SQLite 数据库 `state.sqlite3` 保存用户、机构、角色、权限、应用、接口、数据源、标准元数据、映射、任务和执行历史，`runs/` 保存日志。同一存储目录只能由一个控制台进程使用。PostgreSQL、MySQL 和 Oracle 用于连接业务数据源。
- 升级后首次启动会在一个事务中导入旧版 `state.json`。完成后读写 SQLite，原 JSON 文件保留供回退核对。备份时应停服务并一起复制 SQLite 文件和 `runs/` 目录。旧 JSON 只包含迁移前的数据。
- 账号密码以 Argon2id 哈希保存。同步使用的数据库连接密码保存在 SQLite 中，未加密。Unix 上数据库文件仅允许所有者访问，备份或复制时也要保护数据库凭据。页面和作业 JSON 预览会隐藏已保存的数据库密码。
- 当前版本支持批量同步和本机调度，暂不支持 CDC、增量断点、集群调度、自动建目标表或表名模式展开。跨库同步前请验证高精度数值、时间、二进制和数据库特有类型的映射。

## 常见问题

| 问题 | 排查方式 |
| --- | --- |
| 控制台启动失败 | 检查端口是否已占用，必要时用 `--port` 指定其他端口。若存储目录被锁定，检查是否已有实例使用该目录。 |
| 能连接但加载不到表或字段 | 检查当前数据库、schema 和账号权限。也可以手动填写 `schema.table` 和字段。 |
| Oracle 报动态库加载错误 | 检查 Instant Client 是否安装、CPU 架构是否匹配以及动态库是否在系统加载路径中。 |
| 报列数不匹配 | 检查查询结果与目标字段数量、顺序是否一致，尤其是使用 `SELECT *` 时。 |
| 定时运行时出现重复键 | 检查查询范围是否重复。MySQL 目标可按业务选择更新模式，其他目标需在查询和作业设计中处理重复执行。 |

## 开发与验证

```bash
cargo test --locked
```

`src/main.rs` 实现命令行和同步流程，`src/db/` 是数据库驱动适配，`src/web.rs` 提供 Web API 和调度，`src/access.rs` 和 `src/web_access.rs` 实现登录与权限，`src/web_data.rs` 提供数据查询和接口管理，`web/` 存放控制台页面。

此前已用临时 PostgreSQL 验证从页面配置、实际写入、停止任务到服务重启后的调度。数据浏览和发布接口已用临时 PostgreSQL 和 MySQL 数据库验证。Oracle 验证覆盖构建、JDBC 配置及通过模拟连接执行目录和分页查询的测试。

## 致谢

作业格式参考 [Alibaba DataX](https://github.com/alibaba/DataX)，控制台工作流程参考 [DataX-Web](https://gitee.com/airuhuakai/datax-web)。仓库附带的 MIT 许可文件对应 [ponytail 技能](.claude/skills/ponytail/LICENSE)。
