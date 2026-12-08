# Batata Server

Batata is a Nacos-compatible service discovery and configuration management
server. This archive contains a prebuilt server, configuration files and
start/stop scripts. No Rust toolchain, Java or external database is required
for the default embedded mode.

## Layout

```
batata-server-<version>-<target>/
├── bin/
│   ├── startup.sh / shutdown.sh       # Linux and macOS
│   └── startup.cmd / shutdown.cmd     # Windows
├── conf/
│   ├── application.yml                # main configuration
│   ├── cluster.conf                   # cluster membership template
│   ├── announcement_en-US.conf
│   ├── announcement_zh-CN.conf
│   └── console-guide.conf
├── console-ui/                        # built batata-ui SPA (served on 8081)
├── logs/                              # created on first start
├── data/                              # created on first start; RocksDB data
├── README.md / README_CN.md
├── LICENSE
└── batata-server                      # batata-server.exe on Windows
```

## Start

Linux / macOS:

```bash
cd batata-server-<version>-<target>
./bin/startup.sh                       # standalone + embedded (recommended)
./bin/startup.sh -p mysql              # standalone + external MySQL
./bin/startup.sh -p postgres           # standalone + external PostgreSQL
```

Windows (Command Prompt):

```bat
cd batata-server-<version>-<target>
bin\startup.cmd
bin\startup.cmd -p mysql
```

The script waits up to 60 seconds for the liveness endpoint and prints the
server PID. Startup details and server logs are in `logs/startup.log`.

Options:

| Option | Description | Default |
| --- | --- | --- |
| `-p` | Storage platform: `embedded`, `mysql`, `postgres` | `embedded` |
| `-C` | Config file path (Unix: `startup.sh`, Windows: `startup.cmd`) | `conf/application.yml` |
| `-s` | Server binary name | `batata-server` / `batata-server.exe` |

The release package supports **standalone mode only**. For cluster deployments,
build from the source repository, which ships `deploy/k8s/` and
`deploy/compose/` assets.

## Initialize the admin user

On first startup, create the default admin account:

```bash
curl -X POST http://localhost:8848/nacos/v3/auth/user/admin \
  -d "username=nacos&password=nacos"
```

## Stop

Linux / macOS:

```bash
./bin/shutdown.sh
```

Windows:

```bat
bin\shutdown.cmd
```

The stop script reads only `logs/batata.pid` written by the matching start
script. It never searches by process name, so unrelated Batata processes on
the same host are left untouched. It waits up to 30 seconds for a graceful
shutdown before force-stopping that single PID.

## Configuration

All runtime configuration lives in `conf/application.yml`. The start scripts
anchor `batata.home`, the embedded data directory and the log directory to the
package root, so the archive is self-contained and can be extracted anywhere.
Any key can also be overridden on the command line as
`--batata.<key>=<value>`.

Common keys:

| Key | Description | Default |
| --- | --- | --- |
| `batata.server.main.port` | HTTP API port | `8848` |
| `batata.console.main.port` | Web console port | `8081` |
| `batata.console.ui.enabled` | Built-in console UI | `true` |
| `batata.console.ui.dir` | Console UI assets | `<package>/console-ui` |
| `batata.persistence.embedded.data_dir` | Embedded RocksDB path | `<package>/data` |
| `batata.logs.path` | Server log directory | `<package>/logs` |
| `batata.plugin.consul.enabled` | Consul compatibility API | `false` |
| `batata.plugin.apollo.enabled` | Apollo compatibility API | `false` |
| `batata.server.http.access_log.enabled` | HTTP access log | `false` |
| `batata.otel.enabled` | OpenTelemetry export | `false` |

The four compatibility/tracing switches are compiled into every release binary
and read at startup; restart the server after changing them. The start scripts
pass the console UI directory explicitly, so the archive works from any current
working directory.

## Troubleshooting

- Server does not become ready: check `logs/startup.log`.
- Address already in use: another process owns port 8848 or 8081.
- RocksDB permission errors: extract the archive to a writable directory;
  the start script creates `data/` and `logs/` under the package root.

## License

Apache License 2.0. See `LICENSE`.
