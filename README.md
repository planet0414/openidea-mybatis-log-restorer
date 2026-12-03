# MyBatis Log Restorer

OpenIDEA 插件：把 MyBatis 日志里的 `Preparing` / `Parameters` 还原成可直接执行的 SQL。

## 两种用法

面板分两个页签，各管一条路径，数据互不覆盖：

| 页签 | 干什么 |
|---|---|
| **日志检测 SQL** | 打开面板就自动找日志文件，找到即接管；之后文件每追加一段日志，插件就增量解析并把新 SQL 推到这一页 |
| **输入转换** | 把 `Preparing` / `Parameters` 两行日志粘进来，点「还原 SQL」，结果留在这里并进历史记录；选中日志按 `Alt+Shift+M` 也能直接还原 |

页签右上角有当前条数；切换页签不会丢内容。

每个页签的工具栏里都有搜索框，按 SQL 正文、表名、日志类名、SQL 类型、参数原值/回填值过滤，
计数显示成「命中 / 总数」；`/` 聚焦搜索框，`Esc` 清空，「复制全部」只复制过滤后的结果。
卡片头会显示**该条日志的时间戳**（`2026-12-03 15:41:02.318` 这种），日志里没有时间就不显示。

## 自动找日志文件

打开「日志检测 SQL」页签时，插件按三路去猜日志在哪：

1. **读配置**：`logback*.xml` / `log4j2*.xml` 里的 `<file>`、`fileName`，
   `application*.yml|yaml|properties` 里的 `logging.file.name` / `logging.file.path`；
   `${LOG_PATH:-logs}` 这类带默认值的变量会展开，相对路径按所在模块（有 `pom.xml` 或 `build.gradle` 的那层）解析。
2. **试约定路径**：`logs/app.log`、`logs/spring.log`、`target/logs/app.log`、`log/app.log` 等十几个常见落点。
3. **扫 `**/*.log`**：兜底（被 gitignore 的文件扫不到）。

结果按「有没有 MyBatis 日志 → 最后写入时间」排序，然后：

- **只有一个候选** → 直接接管，状态条写「自动接管」，旁边是「更换检测日志」和「停止检测」；
- **多个候选** → 列出来，每行显示大小、最后写入时间、是否含 SQL，点一行即接管；
- **一个都没有** → 逐项说明断在哪一步（没配 logback / 配了但没生成 / 被 gitignore），
  并给出可直接复制的 `logging.file.name` 片段。

### 在面板里切换日志文件

点在监听时状态条右侧的「更换检测日志」，就地展开当前工作区的日志列表（不弹系统文件框）：

```
当前工作区的日志文件                     4 个 · 点一行切换
✓ logs/app.log          2.1 MB · 3 分钟前 · 配置      [监听中]
  logs/sql.log          84 KB  · 12 分钟前 · 约定     [有 SQL]
  target/logs/app.log   1.2 MB · 1 天前 · 扫描        [无 SQL]
  logs/app.log.2026-12-02.0.gz  3.4 MB · 1 天前 · 扫描 [归档]
[重新检测]                              [浏览其他文件…]
```

点一行直接切过去，从该文件末尾重新读（两份日志的时间戳会交错，混排没有意义）。
手动切过的文件记为手动选择，之后自动探测不会再抢回默认路径；`Esc` 或点面板别处收起。
列表为空说明之前那个文件被轮转或删掉了，用「重新检测」重跑探测，或「浏览其他文件…」手动选。

### 停止之后

点「停止检测」只是停掉读取，**已经还原出来的 SQL 不会消失，也不用先清空才能换文件**：

- 状态条变成「已停止检测 · app.log」，文件名压暗但仍显示，一眼看出停的是哪个；
- 右边保留「更换检测日志」，可以直接切到工作区里的另一个文件（这一行会标「上次监听」）；
- 右边的「开始检测」是续听：直接接着读刚才那个文件，不再弹文件选择框；
  那个文件被删了才会退回弹框。

已经在监听但文件里还没有 `Preparing:` 行时，空态会单独提示「文件在动，但还没有 MyBatis 日志」，
并列出三个常见原因（日志级别没开、服务还没收到请求、日志已滚动到别的文件）。

手动选过（点过候选或弹框选过）的路径会记下来，之后永久优先；点了「停止检测」的文件本次会话不再自动接管
（想接着看就点「开始检测」，那是明确的动作，不受此限制）。
不想要自动检测就在 **设置 › 插件 › MyBatis Log Restorer › 打开面板时自动查找日志文件** 关掉。

> 为什么不是「直接读 IDE 控制台」：OpenIDEA 的插件 API 不向插件暴露 Run/Debug 控制台内容
> （宿主只提供 `set_console_rules`，用于插件给控制台行上色，WIT 注释写明 *the plugin never sees the output*）。
> 所以实时模式读的是**日志文件**。让 Spring Boot 输出到文件即可，例如 `logback-spring.xml`：

```xml
<appender name="FILE" class="ch.qos.logback.core.rolling.RollingFileAppender">
  <file>logs/app.log</file>
  <rollingPolicy class="ch.qos.logback.core.rolling.TimeBasedRollingPolicy">
    <fileNamePattern>logs/app.%d{yyyy-MM-dd}.log</fileNamePattern>
  </rollingPolicy>
  <encoder>
    <pattern>%d{HH:mm:ss.SSS} %-5level [%thread] %logger{36} - %msg%n</pattern>
  </encoder>
</appender>

<logger name="com.example.mapper" level="DEBUG"/>
<root level="INFO">
  <appender-ref ref="FILE"/>
</root>
```

项目内的日志（如 `logs/app.log`）走 `project.read`，低风险；项目外的绝对路径需要在授权时同意
`fs.read:~/`。点「开始检测」会先接着读上次的文件，读不到再弹文件选择框；想换文件走面板上的
「更换检测日志」，不用清空列表。路径不再需要手填，设置里没有这一项了。

## 能还原什么

| 场景 | 处理 |
| --- | --- |
| `==>  Preparing:` + `==> Parameters:` | 按 `?` 顺序回填 |
| `<==      Total:` / `<==    Updates:` | 作为影响行数显示 |
| 时间戳 / 线程 / logger 前缀 | 时间戳提到卡片头显示（支持 `yyyy-MM-dd HH:mm:ss.SSS`、ISO `T…+08:00`、log4j2 `@timestamp`），logger 名显示在旁边 |
| log4j2 JSON 布局 | 取 `message` 字段，logger 取 `loggerName` |
| 参数类型 | String/Character 加引号并 `''` 转义；数字原样；Boolean → TRUE/FALSE；日期时间加引号；null → `NULL`；`byte[]` 标注不可还原 |
| 值里带逗号 | `1(Long), a, b(String)` 正确切成两个参数 |
| SQL 里的 `'?'` | 字符串字面量里的问号不会被替换 |
| 多条 SQL | 一次全部还原，面板按顺序排列 |

## 命令

| 命令 | 默认快捷键 |
| --- | --- |
| MyBatis Log Restorer: 还原选中的日志 | `Alt+Shift+M` / `⌘⇧M` |
| MyBatis Log Restorer: 开始实时监听日志文件 | `Alt+Shift+L` / `⌘⇧L` |
| 还原剪贴板里的日志 / 停止实时监听 / 清空面板 / 打开设置 | 查找操作里运行 |

## 开发

```bash
cargo test                     # 解析逻辑单测（不需要 IDE）
openidea-plugin build          # 编译到 dist/plugin.wasm 并 check
openidea-plugin pack           # 打出 <id>-<version>.oiplugin
```

目录：

```
plugin.toml            清单：命令、视图、设置、状态栏、能力
settings.schema.json   设置页 schema
src/lib.rs             命令、事件、面板消息桥、自动接管的取舍
src/detect.rs          找日志文件：配置解析 / 约定路径 / 扫描（纯函数 + 单测）
src/parse.rs           日志解析与 SQL 还原（纯函数 + 单测）
web/index.html         工具窗口面板（自绘 UI，跟随 IDE 主题）
icons/                 插件与视图图标
```

## 权限

| 能力 | 用途 |
| --- | --- |
| `editor.read` | 读当前编辑器选中的日志 |
| `project.read` | 读项目目录内的日志文件（`logs/app.log` 之类） |
| `storage` | 保存历史记录与监听路径 |
| `events` | 订阅文件变更事件（实时监听） |
| `clipboard` | 复制还原后的 SQL |
| `clipboard.read`（可选） | 「还原剪贴板里的日志」命令 |
| `fs.read:~/`（可选） | 监听项目目录之外的日志文件 |

不联网、不执行程序、不修改项目文件。
