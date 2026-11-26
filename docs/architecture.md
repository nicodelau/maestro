# Arquitectura de Maestro (Fases 1 y 2)

Este documento describe la arquitectura del workspace Cargo implementado en la Fase 1 (`docs/specs/0001-fase-1-esqueleto.md`) y ampliado en la Fase 2 (`docs/specs/0002-fase-2.md`), el aislamiento estricto de perfiles y los contratos entre crates.

## 1. Mapa del workspace

El workspace raíz declara 9 crates activos en `crates/*` y mantiene fuera (`exclude`) a `maestro-context` y `maestro-tools` (reservados para fases posteriores).

| Crate | Rol actual (Fases 1 y 2) | Dependencias internas |
|---|---|---|
| `maestro-core` | Tipos de dominio (`Profile`, `AgentKind`, `ProjectId`, `JobId::generate`, `StepId`), `ErrorCode`, `MaestroError`, `Event`/`EventEnvelope` (incluye `StepSkipped`, `PermissionDenied`, `FallbackTriggered`, `NotificationSent`, `ArtifactWritten`), `state` (`job_transition`, `step_transition`), `StepBudget`, `NotifyEvent`, `ports` (`RoleBackend`, `Notifier`, `ControlQueue`, `IdempotencyLedger`), `ProfileGuard` y `RedactedArgv`. | — |
| `maestro-store` | SQLite append-only por perfil (`WAL`, `foreign_keys=ON`), schema v2 con migración transaccional v1→v2 (`schema_v2.sql`): `meta`, `events` (triggers `BEFORE UPDATE`/`DELETE` abortan), `jobs` (con `runner_pid`, `heartbeat_ms`), `job_steps`, `approvals`, `job_controls`, `idempotency` y `agent_sessions`. | `maestro-core` |
| `maestro-engine` | Parser YAML, validación contra JSON Schema Draft 2020-12 embebido (`schemas/workflow.schema.json`), validación semántica acumulativa y módulo `exec`: `RunInputs`, `preflight`, `run_job`, shell sandbox (`run:`), contexto/artefactos, approvals, `when`, `on_fail`, idempotencia y prompts por rol embebidos. | `maestro-core`, `maestro-supervisor` |
| `maestro-router` | Parseo y validación de `router.yaml` (`tools` por rol, `grok.enabled`), resolución de alias, selección de candidatos y `Dispatcher` (`impl RoleBackend`) con fallback de un solo salto `claude → agy` (`gemini-4-neon-xhigh`) + notificación `ntfy` ante `QUOTA_EXHAUSTED`. | `maestro-core`, `maestro-adapters`, `maestro-supervisor` |
| `maestro-adapters` | Builders de comando headless y parsers NDJSON (`stream-json`) para `claude` y `agy`, `AgentEvent::{Activity, Turns}`, denegaciones de permiso evaluadas antes que el éxito, `assert_no_forbidden` y cargador de `tests/fixtures/manifest.toml`. | `maestro-core` |
| `maestro-supervisor` | `Supervisor::run_step_with` (`LlmPolicy`: `--allowedTools`, `--permission-mode`, `--max-turns`, budgets de tokens/turnos), `ProcessSlots` (`flock` entre procesos), `AgyPermits`/`ClaudePermits`, `RealExecutor` (`process_group(0)` + `PR_SET_PDEATHSIG`, `EnvPolicy::{Inherit, Minimal}`), `FakeExecutor`/`ScriptedExecutor` y archivos MCP `0600`. | `maestro-core`, `maestro-adapters` |
| `maestro-notify` | Configuración `~/.config/maestro/<perfil>/notify.toml` (`0600`, tópico aleatorio de 128 bits vía `getrandom`), renderizado tipado (`minimal`/`names`, ≤200 chars), `NtfyNotifier` (`impl Notifier`) y `HttpTransport` (`UreqTransport` con timeout 5 s + 1 reintento; `RecordingTransport` en tests). | `maestro-core` |
| `maestro-tui` | Interfaz Ratatui con marco de color por perfil (`work` ámbar `#F5A623`, `personal` verde agua `#2EC4B6`), tabs de proyectos, keymap `Ctrl-a` (nunca consume `Ctrl-b`), teclas en vivo `a`/`r`/`c` con confirmación, `UiCommand`, proyección incremental `ProjectView`, `RepoArtifactPreview`, sesión atómica `session.json` y modo `--demo`. | `maestro-core` |
| `maestro-cli` | Binario `maestro`: argumentos Clap (`--profile` obligatorio), rutas XDG (`ConfigPaths`), deep-merge de overlays, subcomandos `validate`, `project`, `run`, `approve`, `reject`, `cancel`, `jobs`, `notify test`, señales `SIGINT`/`SIGTERM`, heartbeat de 5 s y tail en vivo de la TUI. | todos los anteriores |

## 2. Flujo de datos

```text
  CLI (maestro --profile <work|personal>)
    │
    ├─► ConfigPaths (XDG por perfil) ──► config_loader (defaults embebidos + deep merge)
    │                                          │
    │                                          ▼
    │                                    LoadedProfile (ProfileConfig, Theme, RouterConfig, ProfileGuard)
    │
    ├─► validate <wf.yaml> ──► maestro-engine::load_workflow ──► ValidatedWorkflow + warnings
    │
    ├─► project list | new ──► ProfileGuard::check_project ──► ~/.config/maestro/<p>/projects/<id>.yaml
    │
    ├─► notify test ──► maestro-notify::load_or_init (~/.config/maestro/<p>/notify.toml, 0600)
    │                     └─► NtfyNotifier (UreqTransport) ──► URL de suscripción solo por stdout
    │
    ├─► jobs | approve | reject | cancel ──► maestro-store (maestro.sqlite v2)
    │                                          └─► job_controls (ControlOrigin::Cli)
    │
    ├─► run <wf> [k=v…] ──► preflight (RunPlan) ──► maestro-engine::exec::run_job
    │     │                                             ├─ run:  RealExecutor (EnvPolicy::Minimal, shlex)
    │     │                                             ├─ role: maestro-router::Dispatcher
    │     │                                             │        ├─ candidato 0 (p.ej. claude)
    │     │                                             │        └─ si QUOTA_EXHAUSTED → ntfy Fallback
    │     │                                             │             + re-ejecución en agy (gemini-4-neon-xhigh)
    │     │                                             │             con checkpoint (sin resume/transcript)
    │     │                                             ├─ ProcessSlots (flock en <state>/locks/)
    │     │                                             ├─ Supervisor::run_step_with (LlmPolicy + budgets)
    │     │                                             └─ Heartbeat 5 s + polling job_controls 250 ms
    │     ▼
    │   <repo>/.maestro/<job>/ (artefactos out, checkpoints/<step>-<attempt>.json, .gitignore="*")
    │
    └─► TUI (--demo | live) ──► maestro-store (maestro.sqlite v2) ──► App::apply_events (tail 100 ms)
                                       ▲                                  │
                                       │ (job_controls: ControlOrigin::Tui) ▼
                                  a / r / c (confirmación)          session.json (atómico)
```

## 3. Componentes incorporados en Fase 2

### 3.1 `maestro-store` v2 (`schema_v2.sql`)
- `Store::open` crea el schema v2 o migra v1 → v2 **en una única transacción** sin perder eventos previos.
- Agrega `runner_pid` y `heartbeat_ms` a `jobs` y crea cuatro tablas proyectadas/operativas:
  - `job_steps`: estado actual por `(job_id, step_id)`, `skipped`, `attempt`, `agent`, `model` y `tokens_total`.
  - `approvals`: solicitudes `pending`/`approved`/`rejected` con resumen de ≤200 caracteres; la primera resolución gana y una segunda devuelve `POLICY_DENIED`.
  - `job_controls`: cola entre procesos (`cancel`, `approve`, `reject`) con `origin` (`tui`, `cli`, `signal`).
  - `idempotency`: registra `sha256(key)` (nunca la key cruda) con estados `started`/`done` para evitar re-ejecuciones duplicadas.
- Todas las proyecciones se actualizan dentro de la misma transacción que `append`, manteniendo `events` estrictamente append-only.

### 3.2 Motor de ejecución (`maestro-engine::exec`)
- **`preflight`:** resuelve inputs `k=v`, valida `required`, referencias `${var}`, rutas `out` seguras y parseo estático de `run:` antes de iniciar el job (`WORKFLOW_INVALID` → exit `2`). Emite warnings para `fanout` y `on_conflict` (no ejecutados en Fase 2).
- **Pasos `run:`:** se parsean con `shlex` (sin `sh -c`; solo se permite `&&`), validando binario en allowlist (nunca `tmux`), argumentos de ruta dentro de `repo_root`, `cwd = repo_root` y `EnvPolicy::Minimal` (`MAESTRO_JOB`, `MAESTRO_ARTIFACTS`, `TERM=dumb`, `GIT_TERMINAL_PROMPT=0`).
- **Pasos `role:`:** ensamblan el prompt con la plantilla embebida del rol (`crates/maestro-engine/src/prompts/<role>.md`), `skill:` y bloques de `context` (artefactos previos, inputs, `repo:<path>` bloqueando `.git/` y archivos sensibles, `diff` y `test_failures:trim(n)`). Topes: 32 KiB por ítem (truncado con warning) y 128 KiB totales (`BUDGET_EXCEEDED`).
- **Artefactos y checkpoints:** cada corrida escribe bajo `<repo>/.maestro/<job>/` (creando `.maestro/.gitignore` con `*` sin tocar el `.gitignore` del repo). Antes de cada paso `role:` se persiste `checkpoints/<step>-<attempt>.json`.
- **Control de flujo:** soporta `when` (fail-closed si referencia campos inexistentes), `approval:` (espera resolución vía `job_controls`), `on_fail.retry_with` (tope efectivo de 1 reintento, con `resume` si repite agente) e idempotencia (`Fresh`, `AlreadyDone`, `Uncertain`).

### 3.3 `Dispatcher` y fallback (`maestro-router`)
- `Dispatcher` implementa `RoleBackend` sobre `Supervisor` y `Notifier`.
- Arranca siempre con el candidato primario del rol en `router.yaml` y pasa `tools` del rol como `--allowedTools` en Claude (rechaza `*`, `Bash`, `Bash(*)` o `bypass` en carga).
- **Fallback de un solo salto:** únicamente si el candidato 0 devuelve `QUOTA_EXHAUSTED` y `next_candidate` encuentra un agente distinto:
  1. Emite `Event::FallbackTriggered`.
  2. Envía `NotifyKind::Fallback` vía `maestro-notify` (si falla, registra `Warning` `NETWORK` y continúa).
  3. Re-ejecuta el **mismo paso** en `agy` (`gemini-4-neon-xhigh`) usando el prompt original más el **checkpoint** (nunca el transcript ni `--resume`/`--conversation`).
- Cualquier otro error (`POLICY_DENIED`, `TIMEOUT`, `OUTPUT_INVALID`, `AUTH_REQUIRED`, etc.) no dispara fallback. `Grok` con `grok.enabled = false` devuelve `ADAPTER_UNSUPPORTED`.

### 3.4 Concurrencia y slots entre procesos (`maestro-supervisor`)
- **`ProcessSlots`:** aplica `flock(LOCK_EX | LOCK_NB)` sobre `<state>/locks/{agy-<n>,agy-<project>-<n>,claude-<n>}.lock` para sostener los límites entre múltiples `maestro run` simultáneos (`agy`: ≤3 por perfil, ≤2 por proyecto; `claude`: 1 por perfil; el fallback cuenta en estos límites).
- **Ciclo de vida del runner:** `maestro run` corre en primer plano (decisión D3) con heartbeat cada 5 s. Al arrancar `run` o la TUI, los jobs vivos con heartbeat >30 s se marcan `blocked` (`"runner lost"`) sin enviar señales OS.
- **Señales:** el primer `SIGINT`/`SIGTERM` encola `Control::Cancel` (`origin=signal`) y dispara cancelación ordenada (`SIGTERM` al grupo → 5 s de gracia → `SIGKILL`); el segundo envía `SIGKILL` a los grupos propios registrados y sale con `130`.

### 3.5 Notificaciones (`maestro-notify`)
- Archivo `~/.config/maestro/<perfil>/notify.toml` creado con `O_CREAT|O_EXCL` en modo `0600` dentro de directorio `0700`. Si tiene permisos abiertos (`mode & 0o077 != 0`), falla con `CONFIG_INVALID` sin enviar nada.
- Tópico aleatorio `mae-<32 hex>` (128 bits de `getrandom`); los campos antiguos de tópico en `profiles/` y proyectos quedan deprecados e ignorados.
- Mensajes armados únicamente desde `NotifyEvent` (`Fallback`, `WaitingApproval`, `JobBlocked`, `JobDone`, `Test`) con `detail = "minimal"` por defecto en `work` (sin nombres de proyecto/workflow) y `"names"` en `personal`.
- `UreqTransport` usa `ureq` con timeout de 5 s y 1 reintento; ningún otro crate realiza llamadas de red.

## 4. Aislamiento estricto de perfiles

- `--profile <work|personal>` es obligatorio en todo comando y no se cambia en caliente.
- Los defaults de `profiles/{work,personal}/{profile.toml,allowlist.toml,theme.toml,router.yaml}` se embeben en el binario mediante `include_str!`.
- Si el usuario coloca overlays en `$XDG_CONFIG_HOME/maestro/<p>/` (fallback `~/.config/maestro/<p>/`), se aplica **deep merge** (mapas/tablas se combinan recursivamente, listas se reemplazan).
- Un overlay nunca puede alterar `name` ni `profile` (`ErrorCode::ProfileMismatch`).
- Una sesión del perfil `<p>` jamás lee archivos bajo el directorio de configuración o estado del otro perfil.
- El estado vive en `$XDG_STATE_HOME/maestro/<p>/` (fallback `~/.local/state/maestro/<p>/`):
  - `maestro.sqlite`: una única base SQLite por perfil con columna `project_id`. Abrir una base marcada con otro perfil en `meta.profile` falla con `PROFILE_MISMATCH`.
  - `session.json`: orden de tabs, tab activa, tab previa y estado de zoom. Se escribe atómicamente (tmp + `fsync` + `rename`). Si está corrupto se respalda a `session.json.corrupt-<ts_ms>`; si pertenece a otro perfil falla con `PROFILE_MISMATCH`.
  - `mcp/`: configuraciones MCP efímeras por paso con permisos `0600`.
  - `locks/`: archivos de lock `flock` de `ProcessSlots` por perfil y proyecto.

## 5. Invariantes de seguridad y contratos

1. **Solo suscripción:** si `claude` reporta `init.apiKeySource != "none"`, el supervisor termina el proceso de inmediato y clasifica el paso como `PAID_API_REQUIRED`. `total_cost_usd` se conserva solo como equivalente de lista informativo (`list_price_equivalent_usd`).
2. **Validación previa por tipo:** el motor devuelve un `ValidatedWorkflow` con constructor privado de crate y `preflight` produce un `RunPlan` antes de iniciar; un workflow inválido no puede llegar al ejecutor.
3. **Allowlist y políticas pre-spawn:** `ProfileGuard` valida perfil, globs de repositorio, directorios de workflows, binarios y servidores MCP. El binario `tmux` es rechazado siempre, incluso si apareciera en la allowlist. `assert_no_forbidden` bloquea `-c`, `--continue`, `--dangerously-skip-permissions`, `--yolo`, `bypassPermissions` (y `--effort`/`--mode` en `agy`) tanto en el builder como antes de `spawn`.
4. **Permisos headless intactos:** en Claude, `permission_denials` no vacío se evalúa **antes** que el éxito (decisión D7) y deja el paso en `waiting_approval` con `POLICY_DENIED`. Aprobar re-ejecuta una vez agregando solo los tools denegados exactos (nunca `*`, `Bash` ni `Bash(*)`).
5. **MCP por paso:** `claude` siempre se invoca con `--strict-mcp-config --mcp-config <path>`. En `agy`, declarar `mcp:` produce únicamente un warning no bloqueante (decisión de Fase 1).
6. **Resume controlado:** `--resume` (Claude) y `--conversation` (agy) solo aceptan IDs previamente registrados en `agent_sessions` (`SessionRegistry::is_recorded`) y nunca se usan en un fallback.
7. **Grupos de procesos y señales:** cada hijo corre con `process_group(0)` y `PR_SET_PDEATHSIG(SIGTERM)`. El supervisor solo envía `SIGTERM`/`SIGKILL` a pgids creados por él mismo y presentes en su `ProcessGroupRegistry`. La recuperación de runners caídos nunca envía señales.
8. **Event log y `notify.toml` sanitizados:** los argumentos de proceso se guardan como `RedactedArgv` (el prompt se reemplaza por `<prompt sha256:...>`), `LogLine` se trunca a 200 caracteres (tope 200 por paso) y `response_text`/`tool_input` nunca entran al event log. `notify.toml` exige permisos `0600` y ni el tópico ni el token aparecen en logs, eventos, `Debug` ni `stderr`.

## 6. Estrategia de pruebas (Fases 1 y 2)

- **Cero red y cero CLIs reales:** ningún test requiere red ni los binarios `claude`, `agy` o `tmux` (solo `UreqTransport` tiene un test contra loopback `127.0.0.1`).
- **Fixtures:** `maestro-adapters`, `maestro-supervisor` y `maestro-router` validan contra `tests/fixtures/manifest.toml` (fixtures reales capturados en Fase 0 de solo lectura + fixtures sintéticos en `tests/fixtures/synthetic/`).
- **Procesos reales acotados:** `RealExecutor` y `ProcessSlots` se prueban únicamente contra scripts `sh` mínimos en `crates/maestro-supervisor/tests/scripts/` y subprocesos del propio binario de test.
- **Aislamiento de filesystem:** los tests de CLI y E2E inyectan `ConfigPaths` y variables `HOME`/`XDG_*` dentro de `tempfile::TempDir`, con `ScriptedExecutor` y `RecordingTransport`.
- **Snapshots deterministas:** los snapshots Ratatui (`TestBackend` + `insta`) fijan tanto el contenido textual como el color de acento del marco por perfil.

## 7. Documentación relacionada

- Especificación de Fase 1: [docs/specs/0001-fase-1-esqueleto.md](specs/0001-fase-1-esqueleto.md)
- Especificación de Fase 2: [docs/specs/0002-fase-2.md](specs/0002-fase-2.md)
- Hallazgos headless de Fase 0: [docs/decisions/0001-fase-0.md](decisions/0001-fase-0.md)
- Contrato de adapters: [docs/adapters.md](adapters.md)
- Esquema y reglas de workflows: [docs/workflows.md](workflows.md)
- Notificaciones `ntfy`: [docs/notifications.md](notifications.md)
- Procedimiento E2E manual: [docs/e2e-manual.md](e2e-manual.md)
