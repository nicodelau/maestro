# Maestro — TUI para orquestar tus IAs (propuesta)

- Estado: **Draft, sin código ni repo creado**. Nombre `maestro` propuesto, no confirmado.
- Fecha: 26/11/2026, Buenos Aires (UTC-3).
- Base: reutiliza la pre-spec del orquestador laboral (6/11), el piloto PROJ-52 y la memoria compartida en Notion. No la reemplaza: Maestro es la cara visible (TUI) y el motor de workflows de ese mismo controlador.
- Decidido por Nico: workflows en **YAML**; corre en **las dos PCs con perfiles estrictamente separados**; repo **privado** en GitHub personal `nicodelau`.

---

## 1. Objetivos y no-objetivos

**Objetivos**
1. Una sola terminal para lanzar, ver, pausar y aprobar el trabajo de Claude Code, Grok Build CLI y agy.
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
| Claude Code hace las specs y la review | Rol `spec` y `review` → adaptador `claude` por defecto |
| Grok Build implementa por defecto | Rol `implement` → adaptador `grok` |
| agy cuando Claude no tiene cupo, o como implementador alternativo | El router cambia a `agy` **solo** ante `QUOTA_EXHAUSTED` confirmado. Un error de auth, red o permisos no cuenta como falta de cupo |
| Nunca un segundo proceso agy | Semáforo global `agy.max_procs = 1`, que el supervisor controla con un lockfile y verificando el PID |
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
| Agentes | Claude Enterprise, Grok Build y agy con la cuenta laboral | Claude, Grok y agy con las cuentas personales |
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
│  Aprobaciones ◄── Supervisor de procesos (PTY / stream-json) ──► claude │ grok │ agy
│        │                                  │                                    │
│        ▼                                  ▼                                    │
│  Event log (SQLite append-only)   Context packer + caché   Capa de tools/MCP   │
└──────────────────────────────────────────────────────────────────────────────┘
   socket Unix local  ◄── SSH (cliente remoto desde la otra PC, solo perfil work)
```

1. **Supervisor de procesos.** Lanza cada CLI en modo headless como proceso hijo, en su propio grupo de procesos, con timeout por paso y cancelación limpia.
   - Claude: `claude -p --output-format stream-json --verbose`, con `--resume <session>`, `--max-turns`, `--model`, `--allowedTools` y `--permission-mode` (sin bypass). Admite `--json-schema` para salidas estructuradas.
   - Grok Build y agy: según la pre-spec, ambos tienen modo no interactivo con salida JSON o streaming. Los flags exactos (resume, modelo, presupuesto, códigos de error de cupo) **se confirman en el spike de la Fase 0**, porque la PC del laburo estaba offline al escribir esto.
   - Fallback PTY: si un CLI no tiene modo estructurado, se corre en una PTY (`portable-pty`) y se muestra crudo en un panel. Ese adaptador queda en modo "acompañado", sin ejecución desatendida.
   - Parser estricto por adaptador, con fixtures por versión del CLI. Una salida truncada o con JSON inválido es `OUTPUT_INVALID`, nunca un éxito.
2. **Motor de workflows.** Carga el YAML, valida el esquema, arma un DAG y lo ejecuta con estados (`queued → running → waiting_approval → verifying → done / blocked`). Usa los estados, leases, idempotencia y outbox de la pre-spec. El scheduler no usa LLM.
3. **Router.** Elige el agente según el rol del paso (`spec`, `implement`, `review`, `summarize`), el perfil, el cupo observado y la regla "un solo agy". El fallback se define por rol, no es implícito.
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
| Ruteo a modelo barato | Los roles `summarize`, `classify` y `commit-msg` usan el modelo más chico de la suscripción (por ejemplo `--model haiku` en Claude) | |
| Caché | Clave = hash del input empaquetado, el modelo y la versión del prompt. Si se repite, se reutiliza la salida | Volver a correr un workflow después de un fallo de test no repite la pre-spec |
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
    role: spec                            # → claude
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
    role: implement                       # → grok; fallback agy si hay cupo agotado confirmado
    skill: app-workflow-def/implement
    context: [pre-spec.md]
    mcp: [context7]
    budget: { tokens: 120000, turns: 40 }
    out: handoff.json

  - id: verify
    run: make test lint && gitleaks detect --no-banner
    on_fail: { retry_with: implement, max: 1, context: [diff, test_failures:trim(200)] }

  - id: review
    role: review                          # → claude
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
roles:
  spec:      [claude]
  review:    [claude]
  implement: [grok, agy]          # agy solo con QUOTA_EXHAUSTED
  summarize: [claude:haiku]
limits:
  agy: { max_procs: 1 }
fallback_on: [QUOTA_EXHAUSTED]    # nunca AUTH_REQUIRED / POLICY_DENIED / NETWORK
```

## 7. Diseño de la TUI

```
╭─ MAESTRO ─────────────── perfil: WORK ▲ PC laburo ─────────── 08:15 BA ─╮
│ AGENTES              │ WORKFLOW  ticket-to-pr · PROJ-52                  │
│ ● claude   idle  62% │  ✔ fetch ─ ✔ memory ─ ✔ prespec ─ ✔ approve-spec │
│ ◉ grok     run  ▮▮▮▯ │  ✔ branch ─ ◉ implement ─ ○ verify ─ ○ review     │
│ ○ agy      standby   │  ○ approve-pr ─ ○ pr ─ ○ checkpoint               │
│ ─ ctx7 ● ntfy ● mem0○│  paso: implement · turno 12/40 · 06:41            │
├──────────────────────┼───────────────────────────────────────────────────┤
│ TOKENS               │ LOG  grok › implement                    [f]iltro│
│ paso   38.2k / 120k  │ 08:09 edit src/baja/status.go (+42 −3)            │
│ job    71.5k         │ 08:10 run go test ./baja/... → FAIL 2             │
│ caché  hits 3 (−18k) │ 08:11 edit src/baja/status_test.go                │
│ hoy    claude 62%    │ 08:12 run go test ./baja/... → ok                 │
├──────────────────────┴───────────────────────────────────────────────────┤
│ APROBACIONES (1)  ⚑ grok pide: Bash(make migrate)   [a]probar [r]echazar │
╰─ [n]uevo  [p]ausa  [c]ancelar  [d]iff  [l]ogs  [?]ayuda  [q]salir ───────╯
```

- **Paneles:** agentes (estado, cupo observado, MCP activos), grafo o progreso del workflow, log del paso enfocado, medidor de tokens (paso, job, ahorro por caché, cupo del día), barra de aprobaciones siempre visible.
- **Vistas extra:** `d` diff con colores, `j` lista de jobs, `h` historial o replay desde el event log, `w` explorador de workflows con validación en vivo.
- **Estilo:** marco redondeado; el color de acento según el perfil (ámbar work, verde agua personal); íconos de estado ●◉○✔✖⚑; tipografía de la terminal con glifos Nerd Font opcionales; título en ASCII de "MAESTRO" con una batuta en el splash; tema configurable en `profiles/*/theme.toml`. Un guiño a la música (Batuta, Taquilla…): los workflows son "partituras" y los pasos "compases".
- **Teclado primero**, mouse opcional. Funciona por SSH (para el cliente remoto).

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
│   ├── maestro-tui/           # Ratatui: paneles, tema, keymap
│   ├── maestro-core/          # tipos: Job, Step, Event, errores tipados
│   ├── maestro-engine/        # parser YAML, validación, DAG, estados, leases
│   ├── maestro-router/        # roles → agentes, cupo, fallback, semáforos
│   ├── maestro-supervisor/    # procesos, PTY, timeouts, cancelación
│   ├── maestro-adapters/      # claude, grok, agy (+ fixtures por versión)
│   ├── maestro-context/       # packer, presupuestos, caché, recorte de logs
│   ├── maestro-store/         # SQLite: event log, jobs, outbox
│   └── maestro-tools/         # jira, gh, notion, aws-ro, ntfy, mcp
├── workflows/
│   ├── work/ticket-to-pr.yaml
│   ├── work/bugfix-red-green.yaml
│   └── personal/side-project-feature.yaml
├── schemas/                   # workflow.schema.json, prespec.json, handoff.json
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

Orquestá tus agentes de código (Claude Code, Grok Build, agy) desde una sola terminal,
con workflows YAML que gastan pocos tokens.

## Qué hace
- Corre los CLI en modo headless y muestra su progreso, tokens y aprobaciones en una TUI.
- Ejecuta "partituras" (workflows YAML): los pasos deterministas son scripts y solo los pasos de juicio usan un LLM.
- Rutea por rol: specs y review → Claude, implementación → Grok Build, agy si Claude se queda sin cupo.
- Perfiles `work` y `personal` totalmente separados.

## Qué NO hace
- No usa API keys pagas ni saltea permisos de los CLI.
- No hace merge, deploy ni cambios en Jira sin tu aprobación explícita.

## Uso
    maestro --profile work                 # TUI
    maestro run ticket-to-pr ticket=PROJ-52
    maestro remote work                    # desde casa, contra la PC del laburo

## Requisitos
Linux, Claude Code / Grok Build / agy autenticados con suscripción, `gh`, ntfy opcional.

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
7. ¿Grok Build y agy exponen el cupo y un error de cupo inequívoco? Se define en el spike.

## 11. Plan por fases (MVP)

- **Fase 0, spike (sin repo de producto):** grabar fixtures de stream-json de los tres CLI (éxito, error de permisos, cupo, cancelación), confirmar los flags headless y resume, y verificar que se pueden mantener los permisos nativos. Entregable: `docs/adapters.md`.
- **Fase 1, núcleo:** crear el repo, `maestro-core/store/engine` con un executor falso, parser YAML con validación y tests verdes (TDD).
- **Fase 2, un agente:** adaptador Claude, supervisor y una TUI mínima (agentes, progreso, log, aprobaciones). Workflow `ticket-to-pr` hasta la pre-spec en modo acompañado.
- **Fase 3, ruteo:** adaptadores Grok y agy, router con fallback por cupo y semáforo de agy, panel de tokens.
- **Fase 4, ahorro:** caché, context packer, presupuestos, recorte de logs y medición frente a la línea base.
- **Fase 5, perfiles y remoto:** perfil personal en casa, cliente remoto SSH para work, ntfy y tema final.

## 12. Criterios de aceptación (SÍ/NO)

1. ¿`maestro --profile work` arranca la TUI y muestra el estado de claude, grok y agy sin lanzar ningún prompt?
2. ¿Un workflow YAML con un error de esquema se rechaza antes de ejecutar cualquier paso?
3. ¿Un paso `run:` se ejecuta sin invocar ningún LLM y queda registrado en el event log con su exit code?
4. ¿El workflow `ticket-to-pr` sobre un ticket de prueba produce la pre-spec con Claude, la implementación con Grok y la review con Claude?
5. ¿Ante un `QUOTA_EXHAUSTED` confirmado de Claude, el router pasa el paso a agy con el checkpoint y no con el transcript?
6. ¿Un error de auth, red o permisos **no** dispara el fallback a otro agente?
7. ¿Es imposible tener dos procesos agy vivos al mismo tiempo, incluso si dos workflows lo piden?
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
