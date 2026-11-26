# Maestro — TUI para orquestar tus IAs (propuesta)

- Estado: **Draft, sin código ni repo creado**. Nombre `maestro` propuesto, no confirmado.
- Fecha: 26/11/2026, Buenos Aires (UTC-3).
- Base: reutiliza la pre-spec del orquestador laboral (6/11), el piloto PROJ-52 y la memoria compartida en Notion. No la reemplaza: Maestro es la cara visible (TUI) y el motor de workflows de ese mismo controlador.
- Decidido por Nico: workflows en **YAML**; corre en **las dos PCs con perfiles estrictamente separados**; repo **privado** `nicodelau/maestro`.
- **Ruteo nuevo (26/11, reemplaza el default anterior para Maestro):** Claude Code escribe **todas** las specs y reviews con el modelo más potente disponible; las implementaciones van a **agy con el modelo Neon**; cuando la tarea lo amerita, **fan-out a varios agy con el modelo Hydrogen** (subtareas en paralelo → merge → review). Grok Build pasa a ser opcional/fallback.
- **Decisiones del 26/11 (t248u):** fan-out permitido con hasta **3** procesos agy headless propios de Maestro; `claude.top = opus`; Neon con effort **xhigh** y Hydrogen con **medium**; si Claude se queda sin cupo en una spec o review → **aviso al celu por ntfy + el paso pasa a agy Neon xhigh**.

---

## 1. Objetivos y no-objetivos

**Objetivos**
1. Una sola terminal para lanzar, ver, pausar y aprobar el trabajo de Claude Code y agy (y Grok Build como opcional).
2. Diseño visual propio (tema "Maestro"), no un wrapper genérico.
3. Workflows dinámicos propios en YAML que gasten muchos menos tokens que charlar con un agente.
4. Usar las herramientas que ya tenemos (Jira, GitHub, Notion, AWS solo lectura, MCP: context7, mem0, ntfy) sin duplicar lo que hacen los bots.
5. Medir los tokens y el cupo por paso, con datos de los propios CLI.

**No-objetivos**
- No es un chat nuevo ni un comité de modelos que debaten entre sí.
- No usa API keys pagas, agentes cloud de Cursor ni modo "on-demand". Solo las suscripciones.
- No saltea permisos nativos: nada de `--dangerously-skip-permissions`, `--yolo` ni flags equivalentes.
- No mezcla el perfil laboral con el personal, ni comparte datos entre ellos.
- No hace merge, deploy ni cambios en Jira por su cuenta. Cada acción externa pasa por una aprobación en la TUI.
- No tiene failover automático entre PCs en v1.

## 2. Decisiones que se reutilizan (ya tomadas)

| Regla | Cómo la aplica Maestro |
|---|---|
| **Nuevo:** Claude Code escribe todas las specs y reviews con el modelo más potente | Roles `spec` y `review` → `claude` con alias configurable `models.claude.top` = `opus` (decidido) |
| **Nuevo:** las implementaciones van a agy con Neon | Rol `implement` → `agy` con `models.agy.neon` = `gemini-4-neon-xhigh` |
| **Nuevo:** fan-out con varios agy Hydrogen cuando conviene | Paso `fanout:` → hasta 3 subtareas `agy` con `models.agy.hydrogen` = `gemini-4-hydrogen-medium`, cada una en su worktree; después merge y review de Claude |
| **Cambia:** Grok Build pasa a ser opcional/fallback | Solo si `implement` no puede correr en agy (cupo agotado confirmado o adaptador caído) o si un workflow lo pide explícitamente |
| Fallback solo por cupo | El router cambia de agente **solo** ante `QUOTA_EXHAUSTED` confirmado. Un error de auth, red o permisos no cuenta como falta de cupo. **Decidido:** si Claude se queda sin cupo en `spec` o `review` → ntfy al celu de Nico + el paso pasa a agy Neon xhigh |
| **Actualizada (t248u):** "nunca un segundo proceso agy" | Nico autorizó hasta **3** procesos agy headless **propios de Maestro** (`agy.max_procs: 3`). Sigue prohibido tocar la sesión interactiva tmux `0:1` o cualquier agy que Maestro no lanzó (§4.2) |
| Un solo modelo a la vez, sin polling por IA | Por defecto `concurrency: 1` en los pasos LLM. Los pasos de script sí pueden ir en paralelo |
| Permisos nativos intactos | Si el CLI pide aprobación en modo headless, el paso queda en `waiting_approval` y aparece en el panel de aprobaciones |
| Jira es la fuente de verdad. Notion guarda la memoria y los checkpoints | Se lee y escribe Notion solo del dominio del perfil activo |
| Todo el desarrollo de la empresa arranca con los skills de `app-workflow-def` | Los workflows laborales llaman a esos skills (spec, implement, pr, review…) en lugar de prompts propios |
| Criterios de aceptación como preguntas SÍ/NO | El validador del workflow rechaza criterios que no terminen en "?" |
| El controlador es determinista (estado en SQLite, scheduler sin LLM) | Se mantiene el motor determinista. Los modelos solo ejecutan pasos acotados |

## 3. Perfiles y PCs

Hay dos perfiles con archivos, estado y credenciales separados:

| | `work` | `personal` |
|---|---|---|
| Dónde ejecuta | **Solo en la PC del laburo** (regla vigente: las tareas laborales corren únicamente en la PC corporativa) | PC de casa (y la del laburo si Nico lo autoriza) |
| Desde la otra PC | Modo **cliente remoto**: la TUI de casa se conecta por SSH al controlador `work` de la PC del laburo y no ejecuta nada local | Sin acceso desde el perfil `work` |
| Agentes | Claude Enterprise y agy (Grok Build opcional) con la cuenta laboral | Claude y agy (Grok opcional) con las cuentas personales |
| Herramientas | Jira, GitHub example-org, Notion laboral, AWS `my-aws-profile`, MCP context7 | GitHub nicodelau, Notion personal, Cloudflare (solo lectura), MCP context7/mem0 |
| Estado | `~/.local/state/maestro/work/` (SQLite, eventos) | `~/.local/state/maestro/personal/` |
| Notificaciones | Tópico ntfy `work-*` | Tópico ntfy `personal-*` |

Cómo se garantiza la separación:
- El perfil se elige al arrancar (`maestro --profile work`) y no se puede cambiar en caliente.
- Cada perfil tiene su allowlist de binarios, MCP, repos y paths. Un workflow que referencia algo fuera de la lista no carga.
- El color del marco cambia según el perfil, para que se note siempre en cuál estás (ámbar `work`, verde agua `personal`).
- La memoria es por perfil: la DB de Notion WORK o la PERSONAL, y el namespace de mem0 por perfil. Nunca se copia contenido entre ellas.

## 4. Arquitectura

```
┌──────────────────────────── maestro (un binario) ────────────────────────────┐
│  TUI (Ratatui)  ◄── bus de eventos ──►  Motor de workflows (DAG determinista) │
│        ▲                                  │            │                       │
│        │                         Router (rol+cupo)   Pasos script (sin LLM)    │
│        │                                  ▼                                    │
│  Aprobaciones ◄── Supervisor de procesos (PTY / stream-json) ──► claude │ agy×N │ grok?
│        │                                  │                                    │
│        ▼                                  ▼                                    │
│  Event log (SQLite append-only)   Context packer + caché   Capa de tools/MCP   │
└──────────────────────────────────────────────────────────────────────────────┘
   socket Unix local  ◄── SSH (cliente remoto desde la otra PC, solo perfil work)
```

1. **Supervisor de procesos.** Lanza cada CLI en modo headless como proceso hijo, en su propio grupo de procesos, con timeout por paso y cancelación limpia.
   - Claude: `claude -p --output-format stream-json --verbose`, con `--resume <session>`, `--max-turns`, `--model`, `--allowedTools` y `--permission-mode` (sin bypass). Admite `--json-schema` para salidas estructuradas.
   - agy: `agy -p "<prompt>" --output-format stream-json --model <slug> [--effort <nivel>]`. Así figura en la documentación oficial de Antigravity CLI (headless). El evento `init` informa `model` y `permission_mode` (`request-review` por defecto). Está prohibido `--dangerously-skip-permissions`, y `--mode auto` no existe en las cuentas business/enterprise.
   - Grok Build (opcional): según la pre-spec tiene modo no interactivo con salida JSON o streaming. Sus flags, igual que el resume y los errores de cupo de agy, **se confirman en el spike de la Fase 0**, porque la PC del laburo estaba offline al escribir esto.
   - Fallback PTY: si un CLI no tiene modo estructurado, se corre en una PTY (`portable-pty`) y se muestra crudo en un panel. Ese adaptador queda en modo "acompañado", sin ejecución desatendida.
   - Parser estricto por adaptador, con fixtures por versión del CLI. Una salida truncada o con JSON inválido es `OUTPUT_INVALID`, nunca un éxito.
2. **Motor de workflows.** Carga el YAML, valida el esquema, arma un DAG y lo ejecuta con estados (`queued → running → waiting_approval → verifying → done / blocked`). Usa los estados, leases, idempotencia y outbox de la pre-spec. El scheduler no usa LLM.
3. **Router.** Elige el agente y el **modelo** según el rol del paso (`spec`, `review`, `implement`, `fanout-worker`, `summarize`), el perfil, el cupo observado y el límite de procesos agy. El fallback se define por rol, no es implícito. Los modelos se configuran **por alias**, nunca con IDs fijos en el código.

#### 4.1 Selección de modelos (verificado en la PC del laburo el 26/11, agy 1.5.11)

| Alias de Maestro | Qué ejecuta | Estado |
|---|---|---|
| `claude.top` | `claude --model opus` (alias oficial que sigue al Opus más nuevo, hoy Opus 5.5 en la API de Anthropic) | **Decidido por Nico.** Que el plan Enterprise resuelva `opus` a Opus 5.5 se confirma con el campo `model` del primer `init` de stream-json |
| `claude.cheap` | `claude --model haiku` | Documentado |
| `agy.neon` | `agy --model gemini-4-neon-xhigh` | **Confirmado** con `agy models` en la PC del laburo |
| `agy.hydrogen` | `agy --model gemini-4-hydrogen-medium` | **Confirmado** con `agy models` en la PC del laburo |

Lo que devolvió `agy models` en la PC del laburo (agy 1.5.11, 26/11):
- Neon: `gemini-4-neon-{low,medium,high,xhigh}`.
- Hydrogen: `gemini-4-hydrogen-{low,medium,high,xhigh}`.
- También aparecen Carbon, Argon, Orchestrator, Gemini 3.8 Flash, `claude-opus-5-5-*`, `claude-sonnet-5-5-*` y `gpt-oss-120b-medium`, que Maestro no usa.
- En casa falta correrlo; el `probe` lo valida.

Flags confirmados con `agy --help` (1.5.11):
- Ejecución: `-p/--print`, `--model`, `--effort (low|medium|high|xhigh|max)`, `--output-format (text|json|stream-json)`, `--input-format stream-json`, `--print-timeout` y `--mode (accept-edits|auto|plan)`.
- Sesiones: `--conversation <id>` (resume) y `-c/--continue`.
- **Regla de Maestro:** pasa el **slug con el effort incluido** y **no** agrega `--effort`, porque según la documentación agy rechaza un slug con effort combinado con un `--effort` distinto.
- **Nunca** usa `-c/--continue`: retoma "la conversación más reciente", que podría ser la sesión interactiva de Nico. Solo usa `--conversation <id>` con IDs que el mismo Maestro creó y registró.
- **Nunca** usa `--dangerously-skip-permissions`.
- Usa `--print-timeout` como timeout duro por paso.

- En modo `-p`, un slug desconocido **falla con exit ≠ 0** en vez de usar otro modelo en silencio. Maestro lo toma como `ADAPTER_UNSUPPORTED`, no como falta de cupo.
- `probe` corre `agy models` (no consume prompts) y valida que los slugs configurados existan antes de arrancar un workflow.
- `--model` aplica solo a esa ejecución. Maestro nunca usa `/model`, porque cambiaría el default persistente de la sesión interactiva de Nico.
- Fuentes: code.claude.com/docs/en/model-config, antigravity.google/docs/cli/headless y /cli/reference.

#### 4.1b Hallazgos de la Fase 0 (26/11, ADR 0001)

- **3 agy Hydrogen en paralelo funcionan** en worktrees separados: exit 0, `conversation_id` distintos, stderr vacío, unos 7 s cada uno.
- **Claude:** `opus` resuelve a `claude-opus-5-5` y corre con la suscripción (`apiKeySource: none`). El evento `rate_limit_event` trae la utilización de las ventanas de 5 h y 7 d, y la TUI lo usa como medidor de cupo.
- **Errores de Claude:** un error de modelo sale con exit 1 e `is_error: true` aunque `subtype` diga `"success"`. El parser se fija en `is_error`.
- **agy:** no expone cupo. Un slug inválido da exit 1 y `status: ERROR`, sin caer en otro modelo. `--conversation` reanuda con el mismo id.
- **Ahorro medido:** `--strict-mcp-config` con solo las MCP del paso baja el contexto base de Claude de 45.8k a 36k tokens (−22 %). Pasa a ser obligatorio en el adaptador.
- **Pendiente:** fixtures de cupo agotado real, concurrencia con un agy interactivo abierto, pedidos de permiso en headless.

#### 4.2 Fan-out seguro de agy (**decidido por Nico, t248u: hasta 3**)

La regla "nunca un segundo proceso agy" nació para no pisar la sesión interactiva de Nico. Nico la actualizó: Maestro puede correr hasta 3 agy headless propios, con estas garantías:

1. **Procesos propios de Maestro:** cada worker es un `agy -p` headless que Maestro lanza en su propio grupo de procesos, con PID registrado en el event log. Maestro **nunca** se adjunta, envía teclas ni mata nada fuera de sus PIDs, y en particular **no toca la sesión interactiva de Nico en tmux `0:1`**.
2. **Un worktree por worker:** `git worktree add .maestro/wt/<job>/<n> -b maestro/<ticket>/<n>`. Ningún worker escribe en el árbol de Nico ni en el de otro worker.
3. **Tope:** `agy.max_procs: 3` (decidido), que **incluye** cualquier fallback Neon activo, más un `max` por paso. Cuando el CLI informa cupo agotado, el fan-out baja a serie y no reintenta en paralelo.
4. **Subtareas disjuntas:** la spec de Claude declara un `files:` por subtarea. Antes de lanzar, Maestro valida que los conjuntos no se solapen; si se solapan, corre esas subtareas en serie.
5. **Merge determinista:** un script aplica los commits de cada worktree sobre la rama del ticket. Si hay un conflicto, un único worker Neon lo resuelve con solo el diff del conflicto, y después corren los tests y la review de Claude.
6. **Limpieza:** se borran los worktrees y ramas `maestro/*` al cerrar el job, y nunca otras ramas.
7. **Estado compartido de agy:** igual hay que verificar en el spike, en una carpeta de prueba, que 3 `agy -p` concurrentes no se pisan la config, la caché ni el login, y no rompen la sesión interactiva. Si falla, el fan-out baja a serie automáticamente y Maestro avisa.
8. **Nunca `-c/--continue`** (ver §4.1).
4. **Memoria compartida.** Al iniciar un job lee 1 o 2 entradas de Notion del proyecto o ticket. Al cerrar escribe un checkpoint (decisiones, estado, blockers, próximo paso). mem0 o graphiti son opcionales y quedan detrás de una interfaz `MemoryStore`, por si Notion se queda corto.
5. **Capa de tools/MCP.** La usan los pasos script directamente (Jira, GitHub vía `gh`, Notion, `aws --profile my-aws-profile` solo lectura), sin pasar por un LLM. Los agentes reciben solo los MCP que el paso declara (por ejemplo context7 en `implement`).
6. **Event log.** SQLite append-only por perfil: cada evento de proceso, tokens informados, diffs (hash), comandos con su exit code y aprobaciones. Alimenta la TUI, el replay y las métricas. No guarda secretos ni conversaciones completas.
7. **Notificaciones.** ntfy al terminar, al bloquearse o al quedar esperando una aprobación.

## 5. Ahorro de tokens (concreto)

| Estrategia | Cómo | Ejemplo |
|---|---|---|
| Pasos deterministas como scripts | Todo lo que no requiere juicio corre como `run:` sin LLM | Traer el ticket de Jira, crear la rama, correr tests, lint y gitleaks, armar el cuerpo del PR desde una plantilla |
| Context packing | El `context:` del paso declara exactamente qué entra: campos del ticket, spec aprobada, archivos tocados, 1–2 memorias. Con tope de tokens | Al implementar entra la spec (~2k) y no los 78 Markdown |
| Resúmenes encadenados | Cada paso LLM devuelve un `handoff` estructurado (≤300 tokens) que es lo único que recibe el siguiente | La review recibe el handoff y el diff, no el transcript del implementador |
| Solo el diff | La review y la reparación reciben `git diff base...HEAD` y los fallos de test recortados, nunca el repo entero | |
| Ruteo a modelo barato | Los roles `summarize`, `classify` y `commit-msg` usan el modelo más chico de la suscripción (`claude.cheap` = `haiku`) | |
| Modelo top solo donde importa | `claude.top` solo en `spec` y `review`, y la review recibe solo el diff. La implementación usa Neon y las subtareas Hydrogen | |
| Fan-out con contexto mínimo | Cada worker Hydrogen recibe **solo su subtarea**, sus `files:` y los contratos o interfaces que toca, no la spec entera. El merge y la review ven solo el diff combinado | Tres subtareas de unos 3k de contexto cada una, en lugar de un implementador con 15k o más |
| Effort por rol | Decidido: Neon `xhigh` (implementación y fallback de specs y reviews), Hydrogen `medium` (subtareas del fan-out). Va en el slug, así que el YAML solo elige el alias | |
| Caché | Clave = hash del input empaquetado, el modelo y la versión del prompt. Si se repite, se reutiliza la salida | Volver a correr un workflow después de un fallo de test no repite la pre-spec |
| MCP mínimas | Claude siempre con `--strict-mcp-config --mcp-config <solo las del paso>`. Medido: −22 % de contexto base por llamada (45.8k → 36k) | Un "OK" pasa de 45.8k a 36k |
| Reanudar la sesión | `--resume` del mismo CLI dentro de un mismo rol. Al cambiar de agente se pasa el checkpoint, no el transcript | |
| Presupuesto por paso | `budget: {tokens, turns, minutes}`. Al pasarse, el paso se corta y queda `blocked`, sin reintentos infinitos (1 reparación por defecto) | |
| Salidas con esquema | `--json-schema` o validación estricta, para no gastar turnos en "reformateá esto" | |
| Recorte de logs | Los fallos de test se recortan a las primeras N líneas relevantes por script antes de pasarlos al modelo | |

Meta medible: tokens por ticket S frente a la línea base actual (una sesión manual de Claude), medido con `usage` de stream-json. No se promete ningún porcentaje antes de medir.

## 6. Formato de workflows (YAML, decidido)

Por qué YAML y no código: se edita sin compilar, se valida con un JSON Schema, la TUI lo puede graficar y los bots o agentes lo pueden generar. Para lógica compleja hay un escape: un paso `run:` llama a cualquier script.

Ejemplo `workflows/work/ticket-to-pr.yaml`:

```yaml
name: ticket-to-pr
profile: work
inputs:
  ticket: { type: jira_key, required: true }
defaults:
  budget: { turns: 20, minutes: 30 }

steps:
  - id: fetch
    run: maestro-tools jira get ${ticket} --fields summary,description,acceptance,links
    out: ticket.json                      # sin LLM

  - id: memory
    run: maestro-tools notion recall --scope work --topic ${ticket} --limit 2
    out: memory.md

  - id: prespec
    role: spec                            # → claude opus; sin cupo → ntfy + agy neon xhigh
    skill: app-workflow-def/spec
    context: [ticket.json, memory.md, repo:CLAUDE.md]
    budget: { tokens: 40000 }
    output_schema: schemas/prespec.json   # incluye criterios SÍ/NO
    out: pre-spec.md

  - id: approve-spec
    approval: { show: pre-spec.md, notify: ntfy }

  - id: branch
    run: git switch -c feature/${ticket}-${slug}

  - id: implement
    when: ${prespec.parallelizable} == false
    role: implement                       # → agy · gemini-4-neon-xhigh
    skill: app-workflow-def/implement
    context: [pre-spec.md]
    mcp: [context7]
    budget: { tokens: 120000, turns: 40 }
    out: handoff.json

  - id: implement-fanout
    when: ${prespec.parallelizable} == true
    fanout:
      from: pre-spec.md#subtasks          # la spec de Claude lista subtareas con sus files:
      max: 3                              # = agy.max_procs (decidido)
      require_disjoint_files: true        # si se solapan, corre en serie
      worktree: .maestro/wt/${job}/${i}
    step:
      role: fanout-worker                 # → agy · gemini-4-hydrogen-medium
      context: [subtask:${i}, files:${subtask.files}, contracts]
      budget: { tokens: 40000, turns: 20 }
      out: handoff-${i}.json

  - id: merge
    when: ${prespec.parallelizable} == true
    run: maestro-tools git merge-worktrees ${job} --into feature/${ticket}-${slug}   # sin LLM
    on_conflict: { role: implement, context: [conflict_diff] }                     # 1 worker Neon

  - id: verify
    run: make test lint && gitleaks detect --no-banner
    on_fail: { retry_with: implement, max: 1, context: [diff, test_failures:trim(200)] }

  - id: review
    role: review                          # → claude opus; sin cupo → ntfy + agy neon xhigh
    skill: app-workflow-def/review
    context: [pre-spec.md, diff, handoff.json]
    budget: { tokens: 30000 }
    out: review.md

  - id: approve-pr
    approval: { show: [review.md, diff], action: "gh pr create" }

  - id: pr
    run: gh pr create --fill --body-file .maestro/pr-body.md
    idempotency: pr:${ticket}

  - id: checkpoint
    run: maestro-tools notion checkpoint --scope work --topic ${ticket}
```

Router (`profiles/work/router.yaml`):

```yaml
models:                           # alias de Maestro → modelo real (editable sin recompilar)
  claude.top:    opus                        # decidido (t248u)
  claude.cheap:  haiku
  agy.neon:      gemini-4-neon-xhigh         # confirmado con `agy models` (agy 1.5.11)
  agy.hydrogen:  gemini-4-hydrogen-medium    # confirmado con `agy models` (agy 1.5.11)
roles:
  spec:          [claude@claude.top, agy@agy.neon]   # fallback decidido
  review:        [claude@claude.top, agy@agy.neon]   # fallback decidido
  implement:     [agy@agy.neon, grok]                # grok solo como fallback
  fanout-worker: [agy@agy.hydrogen]                  # sin fallback: si no hay cupo, a serie o blocked
  summarize:     [claude@claude.cheap]
limits:
  agy: { max_procs: 3 }           # decidido (t248u); cuenta solo procesos lanzados por Maestro
  never_touch: ["tmux:0:1"]       # sesión interactiva de agy de Nico
  agy_forbidden_flags: ["-c", "--continue", "--dangerously-skip-permissions"]
on_fallback:
  notify: { via: ntfy, topic: "${profile}-maestro", priority: high,
            message: "Claude sin cupo en ${step}: paso a agy Neon xhigh" }
fallback_on: [QUOTA_EXHAUSTED]    # nunca AUTH_REQUIRED / POLICY_DENIED / NETWORK / ADAPTER_UNSUPPORTED
```

## 7. Diseño de la TUI

```
╭─ MAESTRO ─────────────── perfil: WORK ▲ PC laburo ─────────── 08:15 BA ─╮
│ AGENTES              │ WORKFLOW  ticket-to-pr · PROJ-52                  │
│ ● claude·opus   62%  │  ✔ fetch ─ ✔ memory ─ ✔ prespec ─ ✔ approve-spec │
│ ◉ agy·H #1 run  ▮▮▮▯ │  ✔ branch ─ ◉ fanout[3] ─ ○ merge ─ ○ verify     │
│ ◉ agy·H #2 run  ▮▮▯▯ │  ○ review ─ ○ approve-pr ─ ○ pr ─ ○ checkpoint    │
│ ✔ agy·H #3 done      │  fanout: 2/3 corriendo · 1 listo · 06:41          │
├──────────────────────┼───────────────────────────────────────────────────┤
│ TOKENS               │ LOG  agy·H #1 › subtask 1                [f]iltro│
│ paso   38.2k / 120k  │ 08:09 edit src/baja/status.go (+42 −3)            │
│ job    71.5k         │ 08:10 run go test ./baja/... → FAIL 2             │
│ caché  hits 3 (−18k) │ 08:11 edit src/baja/status_test.go                │
│ hoy    claude 62%    │ 08:12 run go test ./baja/... → ok                 │
├──────────────────────┴───────────────────────────────────────────────────┤
│ APROBACIONES (1)  ⚑ agy#1 pide: Bash(make migrate)  [a]probar [r]echazar │
╰─ [n]uevo  [p]ausa  [c]ancelar  [d]iff  [l]ogs  [?]ayuda  [q]salir ───────╯
```

- **Paneles:** agentes (estado, cupo observado, MCP activos), grafo o progreso del workflow, log del paso enfocado, medidor de tokens (paso, job, ahorro por caché, cupo del día), barra de aprobaciones siempre visible.
- **Vistas extra:** `d` diff con colores, `j` lista de jobs, `h` historial o replay desde el event log, `w` explorador de workflows con validación en vivo.
- **Estilo:** marco redondeado; el color de acento según el perfil (ámbar work, verde agua personal); íconos de estado ●◉○✔✖⚑; tipografía de la terminal con glifos Nerd Font opcionales; título en ASCII de "MAESTRO" con una batuta en el splash; tema configurable en `profiles/*/theme.toml`. Un guiño a la música (Batuta, Taquilla…): los workflows son "partituras" y los pasos "compases".
- **Teclado primero**, mouse opcional. Funciona por SSH (para el cliente remoto).

## 7b. Proyectos: una pantalla por proyecto ("tmux adentro de tmux")

Pedido de Nico (t250u): cada proyecto es **su propia pantalla** dentro de Maestro, con sus agentes, workflows, logs, medidor de tokens, repo y perfil. Los proyectos se crean, cambian y cierran con teclas, y los que quedan en segundo plano siguen corriendo.

### Modelo

- **Proyecto** = `{id, nombre, perfil (work|personal), repo_path, workflows, router override, MCP, presupuesto diario}`. Cada uno tiene su **propio** event log, jobs, colas y medidor dentro del estado del perfil (`~/.local/state/maestro/<perfil>/projects/<id>/`).
- **Una instancia de Maestro = un perfil.** Una sesión `--profile work` solo puede abrir proyectos `work`, y lo mismo para `personal`. Si se quiere ver los dos a la vez, se abren dos Maestro, cada uno en su terminal, con colores distintos. No se mezclan nunca.
- **Límites compartidos:** `agy.max_procs: 3` y el cupo de Claude son **globales del perfil**, no por proyecto. El scheduler los reparte con una prioridad por proyecto (por defecto, *round-robin* entre proyectos con jobs listos). Un proyecto en segundo plano no puede dejar sin agy a los demás: `max_agy_per_project` vale 2 por defecto.
- **Segundo plano:** cambiar de pantalla **no pausa** nada. Los jobs siguen en el supervisor (que es el daemon, no la TUI). La barra de tabs muestra el estado de cada proyecto y, si un proyecto de fondo necesita aprobación o falla, aparece un badge y se manda un ntfy.
- **Persistencia:** las pestañas abiertas, el orden, el proyecto activo y el layout de cada pantalla se guardan en `session.json` del perfil. Al reabrir Maestro, todo vuelve igual. Los jobs que seguían corriendo en el daemon se re-adjuntan sin relanzarse.
- **Cerrar ≠ cancelar:** cerrar un proyecto con jobs vivos pide confirmar: (a) dejarlo corriendo oculto, (b) pausar en un checkpoint seguro o (c) cancelar. Nunca se mata un proceso que está escribiendo sin checkpoint.

### Teclas (prefijo `Ctrl-a`, configurable; elegido para no chocar con el `Ctrl-b` de tmux)

| Tecla | Acción |
|---|---|
| `Ctrl-a 1…9` | Ir al proyecto N |
| `Ctrl-a n` / `Ctrl-a p` | Proyecto siguiente / anterior |
| `Ctrl-a Tab` | Volver al último proyecto |
| `Ctrl-a w` | **Selector de proyectos** (búsqueda difusa por nombre o repo, con estado y tokens del día) |
| `Ctrl-a c` | Crear proyecto: asistente con nombre, repo y workflows; el perfil es el de la sesión |
| `Ctrl-a ,` | Renombrar |
| `Ctrl-a x` | Cerrar (con la confirmación de arriba) |
| `Ctrl-a z` | Zoom del panel enfocado (log o diff a pantalla completa) |
| `Ctrl-a a` | Mandar un `Ctrl-a` literal al panel (por ejemplo, a un PTY) |

### Layout con barra de proyectos

```
╭─ MAESTRO · WORK ▲ ───────────────────────────────────────────── 08:45 BA ─╮
│ 1:app-link ◉  2:new-sms-app ⚑1  3:auth-system ✔  4:maestro ○   [Ctrl-a w] │
├──────────────────────┬─────────────────────────────────────────────────────┤
│ AGENTES (app-link)   │ WORKFLOW  ticket-to-pr · PROJ-123                    │
│ ● claude·opus   5%·5h│  ✔ fetch ─ ✔ prespec ─ ✔ approve ─ ◉ fanout[3]      │
│ ◉ agy·H #1  run      │  ○ merge ─ ○ verify ─ ○ review ─ ○ pr              │
│ ◉ agy·H #2  run      │                                                     │
├──────────────────────┼─────────────────────────────────────────────────────┤
│ TOKENS (proyecto)    │ LOG  agy·H #1 › subtask 1                           │
│ hoy  52.1k           │ 08:44 edit internal/bridge/token.go (+12 −2)        │
│ perfil agy 2/3 procs │ 08:45 run go test ./internal/bridge/... → ok        │
├──────────────────────┴─────────────────────────────────────────────────────┤
│ ⚑ 2:new-sms-app espera aprobación: gh pr create    [Ctrl-a 2] para ir      │
╰────────────────────────────────────────────────────────────────────────────╯
```

Íconos de la barra: `◉` corriendo, `⚑N` N aprobaciones pendientes, `✖` falló/bloqueado, `✔` terminado, `○` inactivo. El proyecto activo va resaltado con el color del perfil.

### Configuración: `projects/<id>.yaml` (en `~/.config/maestro/<perfil>/projects/`, fuera del repo)

```yaml
id: app-link
name: app-link
profile: work                       # tiene que coincidir con la sesión, si no, no carga
repo: ~/code/app-link
default_branch: main
workflows: [ticket-to-pr, bugfix-red-green]
router:                             # override opcional sobre profiles/work/router.yaml
  limits: { max_agy_per_project: 2 }
mcp: [context7]
budget: { tokens_per_day: 400000 }
memory: { notion_topic: "app-link" }
notify: { ntfy_topic: "work-maestro" }
layout: default                      # o "focus-log", "review"
```

El repo incluye solo **ejemplos** en `projects/examples/` (por ejemplo `maestro.yaml` personal, apuntando al propio repo). No se versionan proyectos reales de la empresa.

### CLI

`maestro --profile work` abre la última sesión. Además: `maestro --profile work --project app-link`, `maestro project new|list|close <id>` y `maestro attach` (re-adjunta la TUI al daemon de ese perfil).

## 8. Stack

| | Go + Bubble Tea | **Rust + Ratatui** | TS + Ink |
|---|---|---|---|
| Rendimiento y binario | Bueno, un binario | **Excelente, un binario** | Requiere Node 24 |
| Manejo de procesos y PTY | Bueno (`creack/pty`) | **Muy bueno** (`tokio::process`, `portable-pty`) | Correcto (`node-pty`, nativo) |
| Estilo visual | Lip Gloss, muy lindo | **Control total, widgets ricos** | Simple, estilo React |
| Velocidad de desarrollo con agentes | Alta | Media/alta (el compilador ayuda a los agentes) | Alta |
| Riesgo | Bajo | Curva de async y lifetimes | Rendimiento con mucho log y dependencias npm |

**Recomendación: Rust + Ratatui** (en línea con el layout de Cargo pedido): binario único para las dos PCs Arch, procesos async sólidos con tokio, SQLite con `rusqlite`, esquema YAML con `serde_yaml` + `schemars`, y el mejor control del diseño propio. Go/Bubble Tea es la alternativa si Nico prioriza velocidad sobre control visual.

## 9. Layout inicial del repo (propuesto)

Repo privado `nicodelau/maestro`. **No creado todavía.**

```
maestro/
├── Cargo.toml                 # workspace
├── crates/
│   ├── maestro-cli/           # binario: args, perfil, arranque TUI / daemon / remoto
│   ├── maestro-tui/           # Ratatui: paneles, tema, keymap, barra de proyectos, selector
│   ├── maestro-core/          # tipos: Job, Step, Event, errores tipados
│   ├── maestro-engine/        # parser YAML, validación, DAG, estados, leases
│   ├── maestro-router/        # roles → agente@modelo, cupo, fallback, semáforos, fan-out
│   ├── maestro-supervisor/    # procesos, PTY, timeouts, cancelación
│   ├── maestro-adapters/      # claude, agy, grok opcional (+ fixtures por versión)
│   ├── maestro-context/       # packer, presupuestos, caché, recorte de logs
│   ├── maestro-store/         # SQLite: event log, jobs, outbox, sesión y proyectos por perfil
│   └── maestro-tools/         # jira, gh, notion, aws-ro, ntfy, mcp
├── workflows/
│   ├── work/ticket-to-pr.yaml
│   ├── work/bugfix-red-green.yaml
│   └── personal/side-project-feature.yaml
├── schemas/                   # workflow.schema.json, prespec.json, handoff.json
├── projects/
│   └── examples/              # proyectos de ejemplo (los reales viven en ~/.config/maestro/<perfil>/projects/)
├── profiles/
│   ├── work/{profile.toml,router.yaml,theme.toml,allowlist.toml}
│   └── personal/{profile.toml,router.yaml,theme.toml,allowlist.toml}
├── docs/
│   ├── architecture.md
│   ├── workflows.md           # referencia del DSL
│   ├── adapters.md            # flags verificados por CLI y versión
│   └── decisions/             # ADRs
├── tests/fixtures/            # stream-json grabado de cada CLI
└── README.md
```

Los perfiles en el repo **no llevan secretos ni IDs sensibles**: los valores reales van en `~/.config/maestro/<perfil>/` fuera del repo, y `.gitignore` y gitleaks cubren el resto. Como el repo es personal, el perfil `work` contiene solo la estructura, sin código ni datos de la empresa.

### Borrador de README

```markdown
# maestro 🎼

Orquestá tus agentes de código (Claude Code, agy y Grok Build opcional) desde una sola terminal,
con workflows YAML que gastan pocos tokens.

## Qué hace
- Corre los CLI en modo headless y muestra su progreso, tokens y aprobaciones en una TUI.
- Ejecuta "partituras" (workflows YAML): los pasos deterministas son scripts y solo los pasos de juicio usan un LLM.
- Rutea por rol: specs y review → Claude (modelo top configurable), implementación → agy Neon, fan-out paralelo → varios agy Hydrogen en worktrees separados. Grok Build es opcional/fallback.
- Perfiles `work` y `personal` totalmente separados.

## Qué NO hace
- No usa API keys pagas ni saltea permisos de los CLI.
- No hace merge, deploy ni cambios en Jira sin tu aprobación explícita.

## Uso
    maestro --profile work                 # TUI
    maestro run ticket-to-pr ticket=PROJ-52
    maestro remote work                    # desde casa, contra la PC del laburo

## Requisitos
Linux, Claude Code y agy autenticados con suscripción (Grok Build opcional), `gh`, ntfy opcional.

## Estado
Pre-alfa. Ver docs/architecture.md y docs/decisions/.
```

## 10. Decisiones abiertas

1. ¿Se confirma el nombre `maestro`?
2. ¿El perfil `work` corre solo en la PC del laburo y casa actúa como cliente remoto (recomendado, por la regla vigente)? ¿O Nico quiere ejecución laboral también en casa, lo que requiere revisar esa regla?
3. Transporte remoto: ¿SSH a la PC del laburo? Hay que verificar si está disponible y si la empresa lo permite.
4. ¿El código del perfil `work` vive en un repo personal? Hay que confirmar que no choca con políticas de la empresa. El repo no lleva código ni datos de la empresa.
5. ¿mem0 o graphiti desde el MVP, o solo Notion al principio? Recomendado: solo Notion.
6. ¿Relación con Cover? Recomendado: Cover pasa a enviar jobs a Maestro (`submit/status`) en lugar de lanzar Claude por su cuenta.
7. ¿agy (y Grok Build, si se usa) expone el cupo y un error de cupo inequívoco? Se define en el spike.
8. ~~Fan-out paralelo vs "un solo agy"~~ → **Decidido (t248u):** hasta 3 agy headless propios de Maestro, cada uno en su worktree, sin tocar tmux `0:1` ni sesiones interactivas.
9. ~~Modelo top de Claude~~ → **Decidido:** `opus`.
10. ~~Effort de Neon y Hydrogen~~ → **Decidido:** Neon `xhigh` (`gemini-4-neon-xhigh`), Hydrogen `medium` (`gemini-4-hydrogen-medium`). Los slugs están confirmados en la PC del laburo; en casa los valida el `probe`.
11. ~~Fallback de specs y reviews sin cupo de Claude~~ → **Decidido:** aviso al celu por ntfy y el paso pasa a agy Neon xhigh.

## 11. Plan por fases (MVP)

- **Fase 0, spike: ✅ hecho el 26/11 (ver `docs/decisions/0001-fase-0.md`).** Lo planeado era: `agy models` ya se corrió en la PC del laburo (falta en casa), probar concurrencia de `agy -p` en una carpeta de prueba (sin tocar tmux 0:1) y grabar fixtures de stream-json de los CLI (éxito, error de permisos, cupo, cancelación), confirmar los flags headless y resume, y verificar que se pueden mantener los permisos nativos. Entregable: `docs/adapters.md`.
- **Fase 1, núcleo:** crear el repo, `maestro-core/store/engine` con un executor falso, parser YAML con validación y tests verdes (TDD).
- **Fase 2, un agente:** adaptador Claude, supervisor y una TUI mínima (agentes, progreso, log, aprobaciones). Workflow `ticket-to-pr` hasta la pre-spec en modo acompañado.
- **Fase 3, ruteo:** adaptador agy (Neon), router agente@modelo con fallback por cupo, panel de tokens. Grok como adaptador opcional.
- **Fase 3b, fan-out:** worktrees, hasta 3 workers Hydrogen en paralelo (aprobado) después de verificar la concurrencia en el spike, y merge determinista.
- **Fase 4, ahorro:** caché, context packer, presupuestos, recorte de logs y medición frente a la línea base.
- **Fase 4b, proyectos:** barra de tabs, selector, `projects/*.yaml`, sesión persistente y scheduler que reparte agy y cupo entre proyectos.
- **Fase 5, perfiles y remoto:** perfil personal en casa, cliente remoto SSH para work, ntfy y tema final.

## 12. Criterios de aceptación (SÍ/NO)

1. ¿`maestro --profile work` arranca la TUI y muestra el estado de claude y agy (y grok si está habilitado) sin lanzar ningún prompt?
2. ¿Un workflow YAML con un error de esquema se rechaza antes de ejecutar cualquier paso?
3. ¿Un paso `run:` se ejecuta sin invocar ningún LLM y queda registrado en el event log con su exit code?
4. ¿El workflow `ticket-to-pr` sobre un ticket de prueba produce la pre-spec con Claude `opus`, la implementación con `gemini-4-neon-xhigh` y la review con Claude `opus`?
5. ¿Ante un `QUOTA_EXHAUSTED` confirmado de Claude en `spec` o `review`, Maestro manda un ntfy de prioridad alta al celu de Nico y el paso continúa en `gemini-4-neon-xhigh` con el checkpoint en lugar del transcript?
6. ¿Un error de auth, red o permisos **no** dispara el fallback a otro agente?
7. ¿Maestro nunca tiene más procesos agy propios vivos que `agy.max_procs`, incluso si dos workflows lo piden?
8. ¿Cuando un CLI pide un permiso, el paso queda en `waiting_approval` y aparece en el panel de aprobaciones sin que Maestro lo apruebe solo?
9. ¿Ningún comando lanzado contiene flags de bypass de permisos ni usa API keys pagas?
10. ¿Un paso que supera su `budget` se corta y queda `blocked` sin reintentar más allá de `max`?
11. ¿Volver a correr un paso con el mismo input empaquetado reutiliza la caché sin consumir tokens?
12. ¿La review recibe solo el diff, la spec y el handoff, y no el transcript del implementador?
13. ¿El perfil `personal` no puede cargar un workflow ni una herramienta de la allowlist `work`, y viceversa?
14. ¿Desde la PC de casa, el perfil `work` solo funciona como cliente remoto y no ejecuta agentes localmente?
15. ¿El panel de tokens muestra los tokens por paso y por job tomados del `usage` que informa cada CLI?
16. ¿`gh pr create` solo corre después de una aprobación explícita en la TUI y no se duplica al reintentar?
17. ¿El repo pasa gitleaks sin hallazgos y no contiene secretos, código ni datos de la empresa?
18. ¿Para un ticket S, los tokens totales son menores que la línea base de una sesión manual de Claude?
19. ¿Cambiar `claude.top` o `agy.neon` en `router.yaml` cambia el modelo usado sin recompilar?
20. ¿Cada ejecución de agy registra en el event log el `model` que informa el evento `init`, y coincide con el slug configurado?
21. ¿Un slug de modelo inexistente hace fallar el `probe` antes de arrancar el workflow, sin caer en otro modelo?
22. ¿Con `agy.max_procs: 3`, un fan-out de 5 subtareas nunca tiene más de 3 agy de Maestro vivos y termina las 5?
23. ¿Cada worker del fan-out escribe solo en su propio worktree `.maestro/wt/<job>/<n>`?
24. ¿Maestro nunca envía teclas, se adjunta ni mata la sesión tmux `0:1` ni ningún proceso agy que no lanzó él?
25. ¿Dos subtareas con `files:` solapados corren en serie y no en paralelo?
26. ¿Después del merge, los worktrees y ramas `maestro/*` del job se borran y ninguna otra rama se toca?
27. ¿Un paso Claude que pediría consumir usage credits falla con `PAID_API_REQUIRED` en lugar de continuar?
28. ¿Ningún comando agy lanzado contiene `--dangerously-skip-permissions`, `-c`, `--continue` ni `/model`?
29. ¿Los workers del fan-out se lanzan con `gemini-4-hydrogen-medium`, y el `model` del evento `init` lo confirma?
30. ¿Un resume de agy usa solo `--conversation <id>` con un ID que Maestro creó y registró?
31. ¿Si falla la prueba de concurrencia de 3 agy, el fan-out baja a serie y avisa por ntfy?
32. ¿El aviso por ntfy del fallback llega al tópico del perfil activo y nunca al del otro perfil?
33. ¿`Ctrl-a 1…9` cambia al proyecto N y `Ctrl-a w` abre el selector con el estado de cada proyecto?
34. ¿Cambiar de proyecto deja corriendo los jobs del proyecto anterior?
35. ¿Un proyecto en segundo plano que pide aprobación muestra `⚑` en la barra de tabs y manda un ntfy?
36. ¿Cada proyecto muestra solo sus propios logs, workflows y tokens?
37. ¿Al cerrar y reabrir Maestro vuelven los mismos proyectos, el mismo orden y el mismo proyecto activo, y los jobs vivos se re-adjuntan sin relanzarse?
38. ¿Una sesión `--profile work` rechaza abrir un `projects/*.yaml` con `profile: personal`, y viceversa?
39. ¿La suma de procesos agy de todos los proyectos del perfil nunca supera `agy.max_procs: 3`?
40. ¿Un proyecto nunca usa más de `max_agy_per_project` procesos agy a la vez?
41. ¿Cerrar un proyecto con jobs vivos pide elegir entre seguir oculto, pausar o cancelar, y nunca mata un proceso sin checkpoint?
42. ¿El prefijo `Ctrl-a` no interfiere con el `Ctrl-b` de un tmux exterior?
43. ¿Cada llamada de Claude que lanza Maestro incluye `--strict-mcp-config`?
