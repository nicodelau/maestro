# Arquitectura de Maestro (Fase 1)

Este documento describe la arquitectura del workspace Cargo implementado en la Fase 1 (`docs/specs/0001-fase-1-esqueleto.md`), el aislamiento estricto de perfiles y los contratos entre crates.

## 1. Mapa del workspace

El workspace raíz declara 8 crates activos en `crates/*` y mantiene fuera (`exclude`) a `maestro-context` y `maestro-tools` (reservados para fases posteriores).

| Crate | Rol en Fase 1 | Dependencias internas |
|---|---|---|
| `maestro-core` | Tipos de dominio (`Profile`, `AgentKind`, `ProjectId`, `JobId`, `StepId`), `ErrorCode`, `MaestroError`, `Event`/`EventEnvelope`, `ExecutionResult`, tipos de config, `ProfileGuard`, `RedactedArgv` y traits `EventSink`/`SessionRegistry`. | — |
| `maestro-store` | SQLite append-only por perfil (`WAL`, `foreign_keys=ON`): tablas `meta`, `events` (triggers `BEFORE UPDATE`/`DELETE` abortan), `jobs` (proyección en la misma transacción) y `agent_sessions`. | `maestro-core` |
| `maestro-engine` | Parser YAML, validación contra JSON Schema Draft 2020-12 embebido (`schemas/workflow.schema.json`), validación semántica acumulativa con JSON Pointer, `ValidatedWorkflow`/`Plan` y tabla de transiciones de estado. | `maestro-core` |
| `maestro-router` | Parseo y validación de `router.yaml`, resolución de alias a slug de modelo, selección de candidato primario por rol (`Grok` → `ADAPTER_UNSUPPORTED` en Fase 1) y contrato `may_fallback` (solo `QUOTA_EXHAUSTED`). | `maestro-core` |
| `maestro-adapters` | Builders de comando headless y parsers NDJSON (`stream-json`) para `claude` y `agy`, verificación de tokens prohibidos (`assert_no_forbidden`) y cargador de `tests/fixtures/manifest.toml`. | `maestro-core` |
| `maestro-supervisor` | `Executor` (`RealExecutor` con `process_group(0)` y `FakeExecutor` sobre fixtures), registro de pgids propios, timeouts/cancelación (`SIGTERM` → grace → `SIGKILL`), semáforos `AgyPermits`/`ClaudePermits` y archivos MCP `0600` por paso. | `maestro-core`, `maestro-adapters` |
| `maestro-tui` | Interfaz Ratatui con marco de color por perfil (`work` ámbar `#F5A623`, `personal` verde agua `#2EC4B6`), tabs de proyectos, keymap `Ctrl-a` (nunca consume `Ctrl-b`), proyección event-sourced `ProjectView`, sesión atómica `session.json` y datos `--demo`. | `maestro-core` |
| `maestro-cli` | Binario `maestro`: argumentos Clap (`--profile` obligatorio), rutas XDG inyectables (`ConfigPaths`), defaults embebidos + deep-merge de overlays, subcomandos `validate`/`project` y arranque de TUI. | todos los anteriores |

## 2. Flujo de datos

```text
  CLI (maestro --profile <work|personal>)
    │
    ├─► ConfigPaths (XDG por perfil) ──► config_loader (defaults embebidos + deep merge)
    │                                          │
    │                                          ▼
    │                                    LoadedProfile (ProfileConfig, Theme, RouterConfig, ProfileGuard)
    │
    ├─► validate <wf.yaml> ──► maestro-engine::load_workflow ──► ValidatedWorkflow + warnings (mcp en agy)
    │                                 (acumula todos los issues con JSON Pointer; exit 0 ó 2)
    │
    ├─► project list | new ──► ProfileGuard::check_project ──► ~/.config/maestro/<p>/projects/<id>.yaml
    │
    └─► TUI (--demo | live) ──► maestro-store (maestro.sqlite) ──► ProjectView::fold ──► maestro-tui::App
                                       ▲                                                    │
                                       │ (append-only, sin prompts ni response_text)        ▼
                                maestro-supervisor::Supervisor                      session.json (atómico)
                                  ├─ AgyPermits (≤3 perfil, ≤2 proyecto) / ClaudePermits (1)
                                  ├─ McpCatalog → <state>/mcp/<job>-<step>.json (0600)
                                  ├─ maestro-adapters (ClaudeAdapter / AgyAdapter + assert_no_forbidden)
                                  └─ Executor (FakeExecutor en tests / RealExecutor con process_group(0))
```

## 3. Aislamiento estricto de perfiles

- `--profile <work|personal>` es obligatorio en todo comando y no se cambia en caliente.
- Los defaults de `profiles/{work,personal}/{profile.toml,allowlist.toml,theme.toml,router.yaml}` se embeben en el binario mediante `include_str!`.
- Si el usuario coloca overlays en `$XDG_CONFIG_HOME/maestro/<p>/` (fallback `~/.config/maestro/<p>/`), se aplica **deep merge** (mapas/tablas se combinan recursivamente, listas se reemplazan).
- Un overlay nunca puede alterar `name` ni `profile` (`ErrorCode::ProfileMismatch`).
- Una sesión del perfil `<p>` jamás lee archivos bajo el directorio de configuración o estado del otro perfil.
- El estado vive en `$XDG_STATE_HOME/maestro/<p>/` (fallback `~/.local/state/maestro/<p>/`):
  - `maestro.sqlite`: una única base SQLite por perfil con columna `project_id`. Abrir una base marcada con otro perfil en `meta.profile` falla con `PROFILE_MISMATCH`.
  - `session.json`: orden de tabs, tab activa, tab previa y estado de zoom. Se escribe atómicamente (tmp + `fsync` + `rename`). Si está corrupto se respalda a `session.json.corrupt-<ts_ms>`; si pertenece a otro perfil falla con `PROFILE_MISMATCH`.
  - `mcp/`: configuraciones MCP efímeras por paso con permisos `0600`.

## 4. Invariantes de seguridad y contratos

1. **Solo suscripción:** si `claude` reporta `init.apiKeySource != "none"`, el supervisor termina el proceso de inmediato y clasifica el paso como `PAID_API_REQUIRED`. `total_cost_usd` se conserva solo como equivalente de lista informativo (`list_price_equivalent_usd`).
2. **Validación previa por tipo:** el motor devuelve un `ValidatedWorkflow` con constructor privado de crate; un workflow inválido no puede llegar al ejecutor.
3. **Allowlist y políticas pre-spawn:** `ProfileGuard` valida perfil, globs de repositorio, directorios de workflows, binarios y servidores MCP. El binario `tmux` es rechazado siempre, incluso si apareciera en la allowlist. `assert_no_forbidden` bloquea `-c`, `--continue`, `--dangerously-skip-permissions`, `--yolo`, `bypassPermissions` (y `--effort`/`--mode` en `agy`) tanto en el builder como antes de `spawn`.
4. **MCP por paso:** `claude` siempre se invoca con `--strict-mcp-config --mcp-config <path>`. En `agy`, declarar `mcp:` produce únicamente un warning no bloqueante (decisión de Fase 1).
5. **Resume controlado:** `--resume` (Claude) y `--conversation` (agy) solo aceptan IDs previamente registrados en `agent_sessions` (`SessionRegistry::is_recorded`).
6. **Grupos de procesos y señales:** cada hijo corre en su propio grupo (`process_group(0)`). El supervisor solo envía `SIGTERM`/`SIGKILL` a pgids creados por él mismo y presentes en su `ProcessGroupRegistry`.
7. **Event log sanitizado:** los argumentos de proceso se guardan como `RedactedArgv` (el prompt se reemplaza por `<prompt sha256:...>`), `LogLine` se trunca a 200 caracteres y `response_text` nunca entra al event log.

## 5. Estrategia de pruebas (Fase 1)

- **Cero red y cero CLIs reales:** ningún test requiere red ni los binarios `claude`, `agy` o `tmux`.
- **Fixtures:** `maestro-adapters` y `maestro-supervisor` validan contra `tests/fixtures/manifest.toml` (fixtures reales capturados en Fase 0 de solo lectura + fixtures sintéticos en `tests/fixtures/synthetic/`).
- **Procesos reales acotados:** `RealExecutor` se prueba únicamente contra scripts `sh` mínimos en `crates/maestro-supervisor/tests/scripts/`.
- **Aislamiento de filesystem:** los tests de CLI y E2E inyectan `ConfigPaths` y variables `HOME`/`XDG_*` dentro de `tempfile::TempDir`.
- **Snapshots deterministas:** los snapshots Ratatui (`TestBackend` 100×30 + `insta`) fijan tanto el contenido textual como el color de acento del marco por perfil.

## 6. Documentación relacionada

- Especificación de Fase 1: [docs/specs/0001-fase-1-esqueleto.md](specs/0001-fase-1-esqueleto.md)
- Hallazgos headless de Fase 0: [docs/decisions/0001-fase-0.md](decisions/0001-fase-0.md)
- Contrato de adapters: [docs/adapters.md](adapters.md)
- Esquema y reglas de workflows: [docs/workflows.md](workflows.md)
