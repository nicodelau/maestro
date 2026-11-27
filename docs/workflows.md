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

- Los `inputs` se pasan por CLI como `k=v` (`RunInputs::parse_kv`) o con `--request-file <archivo>` para cargar el input `request` desde disco sin escribir su contenido en argv ni en el event log (solo se registra su sha256 corto). Por seguridad (spec 0003 §4), `--request-file` solo se acepta dentro de `<state_root>/requests/`, regular (no symlink), propiedad del usuario actual, modo `0600` y ≤ 128 KiB (en caso contrario sale con código `2`), y se borra al terminar el job (`done`/`blocked`/`cancelled`) o ante cualquier salida temprana. **No deben contener secretos**: `type: secret` se rechaza con `WORKFLOW_INVALID`.
- **Inputs de tipo `argv`:** un input declarado con `type: argv` recibe una lista de argumentos pre-separada (por ejemplo, desde el campo opcional `check: ["cargo", "test"]` del YAML del proyecto). Un paso `run: ${<input>}` diferido **solo** se habilita para inputs `type: argv`: `preflight` valida `argv[0]` contra `allowlist.binaries` (mismas reglas que `run:`, sin rutas, sin `${...}` ni `tmux`) y ejecuta `argv` tal cual sin re-partir ni interpolar variables (manteniendo el chequeo de rutas dentro del repo). Si el argv está vacío y el paso tiene `when`, se omite en `preflight` y se saltea en ejecución.
- `preflight` verifica inputs requeridos, referencias `${var}` (inputs + `job`, `profile`, `project`), nombres de `out` (sin `/`, `..` ni vacíos) y sintaxis de `run:`.
- Los artefactos de cada job se guardan en `<repo>/.maestro/<job>/` (con `.maestro/.gitignore` propio). Antes de cada paso `role:` se escribe `checkpoints/<step>-<attempt>.json`.
- Si `out` termina en `.json`, se valida como JSON (y contra `output_schema` si está definido).

## Condiciones (`when`), contexto (`context`) y `on_fail`

- `when`: `${<step>.<campo>} (==|!=) (true|false|<int>|"<str>")`, `${inputs.<nombre>} (==|!=) "<str>"`, o `${job.has_check} == true` (verdadero si algún repo del job define `check`). Si referencia un campo inexistente, falla cerrado (`WORKFLOW_INVALID`).
- `for_each_repo: job`: disponible en pasos `run`. Ejecuta el comando en cada repo del job. Con `run: ${repo.check}`, corre el `check` de cada repo del job que tenga uno (corre todos aunque alguno falle, escribe `checks.txt` incluso en fallo, y falla el paso si alguno falló). Con `out` parametrizado (`status-${repo}.txt`, `diff-${repo}.patch`), genera un artefacto por repo (tope de 32 KiB por artefacto con `[truncado]`) que `context` expande respetando el tope total de 128 KiB.
- `context`: artefacto `out` de un paso previo (incluidas plantillas `${repo}` de pasos `for_each_repo: job`), una clave de `inputs`, o un builtin (`diff`, `repo:<path>`, `test_failures:trim(<n>)`). Topes: 32 KiB por ítem (se trunca con warning) y 128 KiB en total (`BUDGET_EXCEEDED`). `repo:` bloquea `.git/` y archivos sensibles (`.env*`, `*.pem`, `*.key`, `id_*`, `*secret*`).
- `on_fail`: `{ retry_with: <step>, max: 1, context?: [...] }`. El máximo efectivo es 1 y nunca reintenta `BUDGET_EXCEEDED`, `CANCELLED` ni `POLICY_DENIED`.
- `acceptance` (top-level y por paso): cada criterio debe ser no vacío y terminar en `?` (regla SÍ/NO).

## Workflow `ask` (uso diario)

Disponible en `workflows/work/ask.yaml` y `workflows/personal/ask.yaml` para lanzar pedidos desde la TUI (`i`/`Enter`) o por CLI (`maestro run ask --project <id> [--ticket KEY] [--repos a,b] --request-file <state_root>/requests/<archivo>.md`):

1. `plan` (`role: spec`, 60k tokens) → `plan.md` corto (≤ 60 líneas).
2. `approve-plan` (aprobación humana mostrando `plan.md`, `notify: ntfy`).
3. `implement` (`role: implement`, 300k tokens) con `plan.md` + `request` → `handoff.md`. Bajo D8, si `agy` termina `SUCCESS` y solo se denegaron acciones `command`, continúa con `Warning` únicamente si el workflow tiene un paso posterior `checks` y algún repo del job tiene `check` no vacío; en cualquier otro caso (sin `check`, denegación mixta o no-`SUCCESS`) sigue el camino de 0002 (`waiting_approval` → reintento único → `blocked`).
4. `checks` (`for_each_repo: job`, `when: ${job.has_check} == true`, `run: ${repo.check}`) corre el `check` de cada repo del job en su carpeta, escribe `checks.txt` incluso si falla alguno, y falla el paso si alguno falló.
5. `status` (`for_each_repo: job`, `run: git status --porcelain --untracked-files=all`) → `status-<repo>.txt` por cada repo del job.
6. `diff` (`for_each_repo: job`, `run: git diff HEAD`) → `diff-<repo>.patch` por cada repo del job (tope de 32 KiB por repo).
7. `review` (`role: review`, 80k tokens) sobre `plan.md`, `handoff.md`, `status-${repo}.txt` y `diff-${repo}.patch` (expandidos por repo del job, hasta 128 KiB totales) → `review.md`.

## Validación por CLI

```bash
maestro --profile personal validate workflows/personal/side-project-feature.yaml
```

Sale con código `0` si es válido o `2` si hay errores (reportados con JSON Pointer, o en JSON con `--json`).
