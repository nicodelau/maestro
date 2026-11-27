# Adapters de Maestro (`claude` y `agy`)

Este documento describe el contrato de `maestro-adapters` para invocar y parsear los CLIs headless de **Claude Code** y **agy** (Fase 1 y Fase 2).

## 1. Contrato común (`maestro_adapters::contract`)

- `Invocation`: describe el prompt, `model_slug`, `max_turns`, `timeout`, `resume`, `mcp_config`, `allowed_tools`, `permission_mode` y `cwd`.
- `CommandSpec`: programa, argumentos, `stdin` opcional, `cwd`, índice del prompt en `args` (para redacción SHA-256 en logs) y `hard_timeout`.
- `AgentEvent`:
  - `Init { model, external_session_id, permission_mode, api_key_source }`
  - `TextDelta(String)`: **nunca** se persiste en el event log.
  - `Usage(TokenUsage)`
  - `Quota(QuotaSnapshot)`
  - `Activity(String)`: resumen seguro de uso de herramientas (≤120 caracteres, sin argumentos ni `tool_input`).
  - `Turns(u32)`: cantidad de turnos reportada por `result.num_turns`.
  - `Finished`
- `Adapter`:
  - `build_command(&self, inv, sessions) -> Result<CommandSpec>`: construye la invocación y ejecuta `assert_no_forbidden` antes de devolverla.
  - `new_parser(&self, requested_model) -> Box<dyn StreamParser>`: crea un parser NDJSON por ejecución.
- `StreamParser`:
  - `feed_line(&mut self, line) -> Vec<AgentEvent>`: procesa una línea NDJSON sin paniquear nunca ante JSON inválido.
  - `finish(self: Box<Self>, exit, stderr_tail, duration_ms) -> ExecutionResult`: consolida el resultado final aplicando el mapeo de errores.

## 2. Claude Code (`ClaudeAdapter`)

- **Comando:**
  ```
  claude -p --output-format stream-json --verbose --model <slug> [--max-turns N] \
    --strict-mcp-config --mcp-config <path> [--resume <id>] \
    [--allowedTools <t1,t2,...>] --permission-mode default|plan
  ```
  El prompt se envía por **stdin** (`prompt_arg_index = None`).
- **Verificación de stdin:** Prompt por stdin verificado el 26/11/2026 con Claude Code 2.1.332: `echo ... | claude -p --output-format stream-json --verbose --model opus --strict-mcp-config ...` → exit 0, result OK, `is_error: false`.
- **Invariantes de seguridad:**
  - `mcp_config == None` → `POLICY_DENIED`.
  - `--strict-mcp-config` se emite siempre.
  - `--permission-mode` usa `default` si no se especifica; en Fase 2 solo se admiten `default | plan`. `acceptEdits`, `bypassPermissions` y cualquier otro valor → `POLICY_DENIED`.
  - `--allowedTools` rechaza con `POLICY_DENIED` los valores vacíos, `*`, nombres pelados de `Bash`, `Write` o `Edit`, comodines `*` fuera de un sufijo `:*` con prefijo no vacío (`Bash(*)`, `Bash(*:*)`, `Bash(:*)`, `Write(*)`, etc.), rutas fuera del repo en `Write`/`Edit`, comas/saltos de línea y cualquier valor que contenga `bypass` (se permiten herramientas acotadas como `Bash(cargo test:*)`, `Bash(cargo test --workspace)`, `Write(src/lib.rs)`).
  - `--resume <id>` solo se permite si `SessionRegistry::is_recorded(AgentKind::Claude, id)` es `true` (en caso contrario `POLICY_DENIED`).
- **Eventos de streaming (Fase 2):**
  - Cada bloque `assistant.message.content[].type == "tool_use"` emite `Activity("tool <name>")` (sin `input`).
  - `assistant.message.usage` emite `Usage` incremental (deduplicado por `message.id` y ajustado con el delta restante al llegar `result`) para cortar el presupuesto *mid-stream*.
  - `result.num_turns` emite `Turns(n)`.
  - `result.permission_denials[]` guarda únicamente `tool_name` en `permission_denials` (nunca serializa `tool_input` en eventos) y deriva en memoria reglas exactas en `denied_tool_rules` (`#[serde(skip)]`) para la re-ejecución aprobada (criterio 39).
- **Mapeo de salida (en orden de prioridad, decisión D7):**
  1. `Timeout` / `Cancelled` si el supervisor cortó la ejecución.
  2. `init.apiKeySource` presente y distinto de `"none"` → `PAID_API_REQUIRED`.
  3. Stream sin evento `result` o con alguna línea JSON inválida → `OUTPUT_INVALID`.
  4. `permission_denials` no vacío → `POLICY_DENIED` (**antes** que el éxito, incluso si `exit == 0 && !is_error`; modifica 0001 §6.1).
  5. `exit == 0 && result.is_error == false` → `Success` (no se usa `subtype`).
  6. `api_error_status == 404` → `ADAPTER_UNSUPPORTED`.
  7. `api_error_status == 429` o último `rate_limit_event.rate_limit_info.status != "allowed"` → `QUOTA_EXHAUSTED`.
  8. `api_error_status ∈ {401, 403}` → `AUTH_REQUIRED`.
  9. Resto → `UNKNOWN`.

## 3. agy (`AgyAdapter`)

- **Comando:**
  ```
  agy -p <prompt> --output-format stream-json --model <slug> --print-timeout <n>s [--conversation <id>]
  ```
  El prompt se pasa en el argumento `-p` (`prompt_arg_index = Some(1)`).
- **Nota sobre `--print-timeout`:** en `agy 1.5.11` la duración lleva unidad explícita en segundos (`<n>s`, donde `0s` significa sin timeout); el builder emite `format!("{}s", timeout.as_secs().max(1))`.
- **Invariantes de seguridad:**
  - Nunca se emiten `--effort` (el effort va incluido en el slug del modelo) ni `--mode`.
  - Un prompt que comience con `/model` (tras `trim_start()`) → `POLICY_DENIED`.
  - `--conversation <id>` solo se permite si `SessionRegistry::is_recorded(AgentKind::Agy, id)` es `true`.
- **Eventos de streaming (Fase 2):**
  - Cada `step_update` con `step_type == "tool"` emite `Activity("<tool_name> <state>")` (sin parámetros).
  - `result.num_turns` emite `Turns(n)`.
- **Mapeo de salida (fail-closed):**
  1. `Timeout` / `Cancelled` del supervisor.
  2. Stream sin `result` o con JSON inválido → `OUTPUT_INVALID`.
  3. `result.denied_actions` no vacío → `POLICY_DENIED` (incluso cuando `exit == 0` y `result.status == "SUCCESS"`, p. ej. auto-denegación de `run_command` en modo headless; se registran en `permission_denials` sin exponer parámetros). Cuando `result.denied_actions` incluye entradas `command`, el parser deriva en memoria (`denied_tool_rules`, `#[serde(skip)]`) los `CommandLine` exactos (en orden y deduplicados) de los pasos `run_command` que terminaron en `DONE` sin clave `output` o en `ERROR` con mensaje de denegación (los comandos que sí corrieron traen `output` en `DONE` y se excluyen).
  4. `exit == 0 && result.status == "SUCCESS"` → `Success` **solo si** `init.init.model == requested_model`; si difiere → `ADAPTER_UNSUPPORTED`.
  5. `result.status == "ERROR"` y `result.error` empieza con `"invalid model selection"` → `ADAPTER_UNSUPPORTED`.
  6. Cualquier otro caso → `UNKNOWN` (en Fase 2 nunca se infiere `QUOTA_EXHAUSTED` para agy, riesgo R5). Si `stderr` contiene una línea `AGY_ERROR:` JSON con `status == "RESOURCE_EXHAUSTED"` o `error_code == 429`, el código sigue siendo `UNKNOWN`, pero `error_detail` se fija en `"agy quota exhausted (429)"` y `on_fail` no reintenta el paso.

## 4. Tokens prohibidos (`assert_no_forbidden`)

Se rechazan con `POLICY_DENIED` tanto en el builder como en el supervisor antes de `spawn`:
- Siempre: `-c`, `--continue`, `--dangerously-skip-permissions`, `--yolo`, `bypassPermissions`, y el binario `tmux`.
- Adicionales en `agy`: `--effort`, `--mode`.

## 5. Fixtures y manifest (`tests/fixtures/manifest.toml`)

Todos los tests de `maestro-adapters` y `maestro-supervisor` corren sin red y sin binarios externos usando `tests/fixtures/manifest.toml`. Los archivos reales de `tests/fixtures/{claude,agy}/` son de solo lectura; los casos sintéticos (incluyendo `synthetic/claude/permission-denied.jsonl` y `synthetic/claude/tool-activity.jsonl`) viven en `tests/fixtures/synthetic/{claude,agy}/` con `synthetic = true`.

## 6. Limpieza de procesos y límite de `PR_SET_PDEATHSIG`

- `RealExecutor` lanza cada proceso hijo en su propio grupo de procesos (`process_group(0)`) y, en Linux, configura `PR_SET_PDEATHSIG(SIGTERM)` antes de `exec`.
- Tanto en `terminate()` (cancelación o timeout) como en `wait()` (salida normal del líder), si el grupo de procesos todavía tiene procesos vivos, el supervisor envía `SIGTERM` al grupo completo, espera una ventana de gracia y escala a `SIGKILL` antes de desregistrar el `pgid` de `ProcessGroupRegistry`.
- **Límite conocido ante muerte abrupta del runner (`SIGKILL` sobre `maestro`):** en Linux, `PR_SET_PDEATHSIG` **no se hereda** a través de `fork()`/`clone()`. Si el proceso `maestro` muere abruptamente con `SIGKILL`, el kernel entrega `SIGTERM` únicamente al hijo directo; los procesos nietos (subprocesos lanzados por `claude`, `agy` o un script) solo terminan si el hijo directo propaga la terminación a su árbol. En la recuperación de runners caídos, Maestro marca el job como `blocked` sin enviar señales a ningún `pgid` cuya pertenencia ya no puede probar.
