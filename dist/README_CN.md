# Batata Server

Batata 是兼容 Nacos 的服务发现与配置管理服务端。本压缩包包含预编译的可执行文件、配置文件和启停脚本。默认的嵌入式模式不需要 Rust 工具链、Java 或外部数据库。

## 目录结构

```
batata-server-<版本>-<平台>/
├── bin/
│   ├── startup.sh / shutdown.sh       # Linux 与 macOS
│   └── startup.cmd / shutdown.cmd     # Windows
├── conf/
│   ├── application.yml                # 主配置文件
│   ├── cluster.conf                   # 集群成员配置模板
│   ├── announcement_en-US.conf
│   ├── announcement_zh-CN.conf
│   └── console-guide.conf
├── console-ui/                        # 已构建的 batata-ui SPA（由 8081 提供）
├── logs/                              # 首次启动时创建
├── data/                              # 首次启动时创建，存放 RocksDB 数据
├── README.md / README_CN.md
├── LICENSE
└── batata-server                      # Windows 下为 batata-server.exe
```

## 启动

Linux / macOS：

```bash
cd batata-server-<版本>-<平台>
./bin/startup.sh                       # 单机 + 嵌入式存储（推荐）
./bin/startup.sh -p mysql              # 单机 + 外部 MySQL
./bin/startup.sh -p postgres           # 单机 + 外部 PostgreSQL
```

Windows（命令提示符）：

```bat
cd batata-server-<版本>-<平台>
bin\startup.cmd
bin\startup.cmd -p mysql
```

启动脚本最多等待 60 秒探测存活接口，并打印服务进程 PID。启动命令和服务日志位于 `logs/startup.log`。

参数：

| 参数 | 说明 | 默认值 |
| --- | --- | --- |
| `-p` | 存储平台：`embedded`、`mysql`、`postgres` | `embedded` |
| `-C` | 配置文件路径（Unix：`startup.sh`，Windows：`startup.cmd`） | `conf/application.yml` |
| `-s` | 可执行文件名 | `batata-server` / `batata-server.exe` |

发布包**仅支持单机模式**。集群部署请从源码仓库构建，仓库中提供 `deploy/k8s/` 与 `deploy/compose/` 配置。

## 初始化管理员账号

首次启动后创建默认管理员账号：

```bash
curl -X POST http://localhost:8848/nacos/v3/auth/user/admin \
  -d "username=nacos&password=nacos"
```

## 停止

Linux / macOS：

```bash
./bin/shutdown.sh
```

Windows：

```bat
bin\shutdown.cmd
```

停止脚本只读取启动脚本写入的 `logs/batata.pid`，**不会按进程名查找**，因此不会误停同一台机器上的其他 Batata 进程。脚本最多等待 30 秒优雅退出，超时后只强制结束该 PID。

## 配置

所有运行时配置都在 `conf/application.yml` 中。启动脚本会把 `batata.home`、嵌入式数据目录和日志目录都锚定到解压目录，因此压缩包是自包含的，可以放在任意路径。任意配置项也可以用命令行覆盖：`--batata.<key>=<value>`。

常用配置：

| 配置项 | 说明 | 默认值 |
| --- | --- | --- |
| `batata.server.main.port` | HTTP API 端口 | `8848` |
| `batata.console.main.port` | Web 控制台端口 | `8081` |
| `batata.console.ui.enabled` | 内置控制台前端 | `true` |
| `batata.console.ui.dir` | 控制台前端资源目录 | `<解压目录>/console-ui` |
| `batata.persistence.embedded.data_dir` | 嵌入式 RocksDB 路径 | `<解压目录>/data` |
| `batata.logs.path` | 服务日志目录 | `<解压目录>/logs` |
| `batata.plugin.consul.enabled` | Consul 兼容 API | `false` |
| `batata.plugin.apollo.enabled` | Apollo 兼容 API | `false` |
| `batata.server.http.access_log.enabled` | HTTP 访问日志 | `false` |
| `batata.otel.enabled` | OpenTelemetry 导出 | `false` |

四个兼容性/链路开关已编译进每个发布包，并在启动时读取；修改后需重启服务。
启动脚本会显式传入控制台前端目录，因此可从任意工作目录启动。

## 故障排查

- 服务迟迟未就绪：查看 `logs/startup.log`。
- 端口被占用：检查 8848 或 8081 是否已被其他进程监听。
- RocksDB 权限错误：把压缩包解压到可写目录，启动脚本会在解压目录下创建 `data/` 和 `logs/`。

## 许可证

Apache License 2.0，详见 `LICENSE`。
