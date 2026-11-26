# Workflows de Maestro

Los workflows son archivos YAML declarativos validados contra `schemas/workflow.schema.json` (JSON Schema Draft 2020-12) y contra las reglas semánticas de `maestro-engine` **antes** de ejecutar cualquier paso.

## Estructura general

```yaml
name: side-project-feature
profile: personal          # "work" | "personal"
inputs:
  feature: { type: string, required: true }
defaults:
  budget: { turns: 20, minutes: 20 }
acceptance:
  - "¿La funcionalidad compila y pasa cargo test?"
steps:
  - id: status
    run: git status --short
    out: status.txt
```

## Tipos de paso (`oneOf`)

Cada paso debe tener un `id` (`^[a-z][a-z0-9-]{0,62}$`) y exactamente uno de:

1. `run`: comando determinista acotado al repo (`cwd = repo_root`, `EnvPolicy::Minimal`). Se parte con `shlex`; solo se permite `&&` como secuencia y se rechazan `|`, `||`, `;`, `&`, `>`, `<`, `` ` ``, `$(`, newlines y `${...}` en el primer token. El binario debe ser un nombre simple en `allowlist.binaries` (nunca `tmux`) y resolverse en un directorio absoluto de `PATH` fuera del repo. Los argumentos con forma de ruta (`/`, `.`, `~`) deben normalizarse dentro de `repo_root`. Admite `idempotency`.
2. `role`: paso LLM (`spec`, `review`, `implement`, `fanout-worker`, `summarize`, `classify`, `commit-msg`). Admite `skill`, `output_schema`, `out`, `mcp` (validados contra `allowlist.mcp`).
3. `approval`: compuerta humana `{ show: string | [string], action?: string, notify?: ntfy | none }`.
4. `fanout` + `step`: abanico paralelo (`max: 1..=3`, `require_disjoint_files: bool`, `worktree`, `from`) con un sub-paso `step` que define `role` (en Fase 2 solo se valida y emite un warning en preflight; ejecutarlo bloquea el job con `ADAPTER_UNSUPPORTED`).

## Inputs, preflight y artefactos

- Los `inputs` se pasan por CLI como `k=v` (`RunInputs::parse_kv`) o con `--request-file <archivo>` para cargar el input `request` desde disco sin escribir su contenido en argv ni en el event log (solo se registra su sha256 corto). **No deben contener secretos**: `type: secret` se rechaza con `WORKFLOW_INVALID`.
- `preflight` verifica inputs requeridos, referencias `${var}` (inputs + `job`, `profile`, `project`), nombres de `out` (sin `/`, `..` ni vacíos) y sintaxis de `run:`. Un paso `run: ${<input>}` diferido (por ejemplo `run: ${check}`) se valida en `preflight` con las mismas reglas de `allowlist.binaries` y shell cuando el valor no está vacío.
- Los artefactos de cada job se guardan en `<repo>/.maestro/<job>/` (con `.maestro/.gitignore` propio). Antes de cada paso `role:` se escribe `checkpoints/<step>-<attempt>.json`.
- Si `out` termina en `.json`, se valida como JSON (y contra `output_schema` si está definido).

## Condiciones (`when`), contexto (`context`) y `on_fail`

- `when`: `${<step>.<campo>} (==|!=) (true|false|<int>|"<str>")` o `${inputs.<nombre>} (==|!=) "<str>"`, donde `<step>` debe ser un paso declarado anteriormente y `<nombre>` un input declarado. Si referencia un campo inexistente, falla cerrado (`WORKFLOW_INVALID`).
- `context`: artefacto `out` de un paso previo, una clave de `inputs`, o un builtin (`diff`, `repo:<path>`, `test_failures:trim(<n>)`). Topes: 32 KiB por ítem (se trunca con warning) y 128 KiB en total (`BUDGET_EXCEEDED`). `repo:` bloquea `.git/` y archivos sensibles (`.env*`, `*.pem`, `*.key`, `id_*`, `*secret*`).
- `on_fail`: `{ retry_with: <step>, max: 1, context?: [...] }`. El máximo efectivo es 1 y nunca reintenta `BUDGET_EXCEEDED`, `CANCELLED` ni `POLICY_DENIED`.
- `acceptance` (top-level y por paso): cada criterio debe ser no vacío y terminar en `?` (regla SÍ/NO).

## Workflow `ask` (uso diario)

Disponible en `workflows/work/ask.yaml` y `workflows/personal/ask.yaml` para lanzar pedidos desde la TUI (`i`/`Enter`) o por CLI (`maestro run ask --project <id> --request-file <archivo>`):

1. `plan` (`role: spec`, 60k tokens) → `plan.md` corto (≤ 60 líneas).
2. `approve-plan` (aprobación humana mostrando `plan.md`, `notify: ntfy`).
3. `implement` (`role: implement`, 300k tokens) con `plan.md` + `request` → `handoff.md`.
4. `checks` (`run: ${check}`, `when: ${inputs.check} != ""`) auto-completado desde el campo opcional `check` del YAML del proyecto; se saltea si está vacío y respeta la allowlist.
5. `review` (`role: review`, 80k tokens) sobre `plan.md`, `handoff.md` y `diff` → `review.md`.

## Validación por CLI

```bash
maestro --profile personal validate workflows/personal/side-project-feature.yaml
```

Sale con código `0` si es válido o `2` si hay errores (reportados con JSON Pointer, o en JSON con `--json`).
