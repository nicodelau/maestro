# Spec 0004 — Proyectos multi-repo, autocompletado de rutas y tickets de Jira

- **Estado:** **aprobada por Nico (t281u, 27/11)** con un cambio: todos los repos son editables y cada job lleva su ticket. Las decisiones van con la ★, con D18 = solo lectura y D21 = sin rama por ticket. Orden de precedencia: **§11 > §10 > §2–§9**. **No implementar** hasta que Nico apruebe la spec y elija las decisiones abiertas (§9).
- **Pedidos:**
  - t279u (27/11): "configurar más de un repositorio por proyecto, ya que puede tener front y back o puedo querer darle contexto de otro lado. También… autocompletar la ruta de donde está el repo".
  - t280u (27/11): "tener los tickets de Jira a mano, para poder… decir: quiero en un proyecto nuevo empezar a desarrollar este ticket de Jira".
- **Base:** main `bc8bc19` (0003 implementada). Se mantiene la seguridad de 0002/0003: sin shell, sin `-c`/`--continue`, sin `--dangerously-skip-permissions`, allowlist por perfil, aprobaciones con el texto exacto.

## 1. Estado actual (relevado en el código)

- `ProjectConfig` (`maestro-core/src/config.rs`) tiene un solo `repo: String` y `check: Option<Vec<String>>`.
- `Guard::check_project` (`maestro-core/src/guard.rs`) valida ese `repo`: no sensible (léxico y canónico), dentro de `allowlist.repos` (léxico y canónico), y valida `check` contra la allowlist.
- `run_cmd::resolve_project` canonicaliza el repo y lo usa como `repo_root`. El runner corre **todo** con `cwd = repo_root`: agentes, `run:`, `git diff HEAD` y `.maestro/` (artefactos del job).
- Claude: `--allowedTools` y `--permission-mode` (sin `--add-dir`). agy: `-p … --model … --print-timeout` (sin `--add-dir`).
- Fuera de maestro, en la PC del trabajo, hay `agy --add-dir` (repetible, **sin modo solo lectura**), `claude --add-dir` y `--disallowedTools`.
- Jira: en la PC del trabajo **no** hay `acli` ni `jira-cli`, y no hay un MCP de Atlassian en la config de Claude. HTTP disponible: `ureq` ya es dependencia del workspace (lo usa `maestro-notify`).

## 2. Multi-repo

### 2.1 Modelo y YAML

```yaml
# ~/.config/maestro/work/projects/tienda.yaml
id: tienda
name: Tienda
profile: work
repos:
  - name: back                 # rol/nombre: [a-z0-9][a-z0-9-]{0,30}, único en el proyecto
    path: ~/code/tienda-api
    mode: edit                 # edit | context (por defecto: edit)
    primary: true              # exactamente un repo edit es primary (por defecto: el primer edit)
    check: ["cargo", "test"]   # opcional, argv; solo para repos edit
  - name: front
    path: ~/code/tienda-web
    mode: edit
    check: ["make", "test"]
  - name: contratos
    path: ~/code/contratos-api
    mode: context              # solo lectura: los agentes lo leen, nunca lo editan
    include: ["openapi/**", "docs/**"]   # opcional (D11): limita qué se expone
```

- **Repo principal:** el agente corre con `cwd` = repo `primary`, y `.maestro/` (artefactos del job) vive ahí. Los demás repos se pasan por ruta absoluta (§2.3) (D9).
- **Mínimos y topes:** al menos 1 repo `edit` y como máximo 8 repos en total. Un repo `context` no puede ser `primary` ni tener `check`.
- **Compatibilidad hacia atrás:** el YAML actual (`repo:` + `check:`) se lee como `repos: [{name: <slug del nombre de la carpeta>, path: <repo>, mode: edit, primary: true, check: <check>}]`.
  - `repo:` y `repos:` juntos son un error de config (exit 2).
  - `ProjectConfig::repos()` devuelve siempre la lista normalizada. `primary_repo()` reemplaza los usos de `.repo`.
  - Al reescribir un proyecto de un solo repo `edit`, sin `include`, se conserva la forma `repo:` (D14).
- **Detección por cwd** (`run` sin `--project`): matchea si el git root de cwd es **cualquier** repo `edit` del proyecto. El job igual corre en el `primary`.

### 2.2 Validaciones, por repo

Se reusa el código de 0003 (`create_project`) y de `Guard::check_project`, aplicado a cada entrada:
- La ruta existe; se expande `~`; se canonicaliza.
- Los repos `edit` deben ser raíz git. Los `context` también por defecto (D12).
- Se rechaza un directorio sensible o un symlink a uno (`~/.ssh`, `/etc`, …), tanto léxico como canónico.
- Dentro de `allowlist.repos` del perfil, léxico y canónico (D13).
- Sin duplicados: ni `name` repetido, ni dos entradas con la misma ruta canónica, ni un repo anidado dentro de otro.
- `check` de cada repo se valida contra la allowlist (primer token), como en 0003.
- Errores con el nombre del repo: `project 'tienda' repo 'front' (~/…/tienda-web) is outside allowlist.repos`.

### 2.3 Cómo ven los repos Claude y agy

- **Bloque de contexto** que el runner inyecta en el prompt de todos los roles: una tabla `nombre | modo | ruta absoluta | rama | HEAD corto`, más la frase fija "Los repos `context` son SOLO LECTURA: no los modifiques".
  - Los repos se nombran como `nombre:ruta/relativa`; el prompt nunca lleva rutas absolutas (§10, E1).
  - Los prompts `spec`/`review` piden que el plan y la review digan qué repo toca cada cambio.
- **Claude** (`plan`, `review`, y `implement` si el router lo eligiera):
  - `cwd = primary`.
  - `--add-dir <ruta>` por cada otro repo `edit` y `context`.
  - `--disallowedTools "Edit(//<ctx>/**)" "Write(//<ctx>/**)" "MultiEdit(//<ctx>/**)" "NotebookEdit(//<ctx>/**)"` (en las reglas de Claude, `//` = ruta absoluta; §10, E3) por cada repo `context`.
  - Las reglas `allowedTools` derivadas de aprobaciones (0002) solo pueden apuntar a repos `edit`. Una regla de escritura sobre un `context` se rechaza al derivarla y el paso va a `blocked`.
- **agy** (`implement`), que no tiene modo solo lectura:
  - `cwd = primary`.
  - `--add-dir <ruta>` por cada otro repo `edit`.
  - Los repos `context` **no** se pasan con su ruta original. Antes del paso, maestro arma un **snapshot de solo lectura** en `<state_root>/ctx/<job>/<name>/` (D10, D11):
    - Contiene los archivos trackeados (`git ls-files -z`), filtrados por `include` y sin nombres sensibles (mismo filtro que `repo:` en `context.rs`).
    - Está copiado en Rust, sin shell. Archivos `0444`, directorios `0555`.
    - Tope: 50 MiB / 20 000 archivos. Si se pasa, el error pide `include:`.
    - Se pasa con `--add-dir <snapshot>`. Se borra al terminar el job.
- **Guardia de integridad**, para Claude y agy y para todo repo `context`:
  - Antes y después de cada paso de agente se toma una huella: `HEAD`, `git status --porcelain=v1 -z --untracked-files=all` y el sha256 de esa salida.
  - Si cambió, el paso falla con `ContextRepoModified{repo}` y el job queda `blocked` sin reintento. Maestro no revierte nada; avisa por ntfy.
  - En agy también se verifica el snapshot (el sha256 de la lista de archivos y mtimes).
- **Denegaciones de agy fuera de los repos `edit`:** si agy pide escribir fuera de los repos `edit` (por ejemplo en el snapshot), es una denegación mixta y rige 0002 (`waiting_approval` → `blocked`). Nunca se aprueba escritura en un `context`: la aprobación muestra "no se puede aprobar: repo de solo contexto".

### 2.4 Checks, status y diff por repo

- `ask.yaml` cambia sus pasos de verificación a la forma `for_each_repo: edit` (construcción nueva del engine, validada en `validate.rs`):
  - `checks`: por cada repo `edit` con `check`, corre su argv con `cwd` = ese repo. Corre todos aunque uno falle; el paso falla si alguno falló (D16). `checks.txt` lleva una sección `### back — cargo test — exit 0` por repo.
  - `status`: `git status --porcelain --untracked-files=all` por repo `edit` → `status.txt` con secciones.
  - `diff`: `git diff HEAD` por repo `edit` → `diff.patch` con un encabezado `### repo front (~/…/tienda-web)` por repo. Tope de 128 KiB por repo y 384 KiB en total; si se corta, se marca `[truncado]`.
- El input `check` (argv único) de 0003 queda deprecado. Si el proyecto tiene `repo:`+`check:`, se mapea al `check` del repo único y el comportamiento es idéntico.
- **D8 con multi-repo:** "hay `check` no vacío" pasa a ser "al menos un repo `edit` tiene `check`".
- **Aprobaciones:** el resumen agrega el repo:
  - `[front] comando: npm test`
  - `[back] Write(src/x.rs)`
  - En la aprobación del plan, la lista de repos `edit` y `context` del job.
- **TUI:** la vista previa del artefacto del paso `diff` muestra pestañas o secciones por repo. El panel del proyecto lista los repos con su modo y `●` si tienen cambios sin commitear.

### 2.5 TUI: modal de proyecto con varios repos

- `Ctrl-a c` (nuevo) y `Ctrl-a r` (editar los repos del proyecto enfocado) abren el modal PROYECTO:
  - Campos `id` y `name` (opcional).
  - Una lista de filas de repo; cada fila tiene `name`, `path`, `mode`, `primary` y `check`.
- **Teclas:**
  - `↑`/`↓` mueven entre campos (y `Shift-Tab` fuera de `path`) (D15).
  - `Tab` autocompleta en el campo `path` (§3) y avanza de campo en los demás. En `path`, `Shift-Tab` cicla los candidatos hacia atrás; para retroceder de campo desde `path` se usa `↑` (§10, E16).
  - `Ctrl-n` agrega una fila de repo; `Ctrl-d` quita la fila enfocada, pidiendo confirmación si tenía datos.
  - `Ctrl-e` alterna `edit`/`context`; `Ctrl-p` marca `primary`.
  - `Enter` guarda; `Esc` cancela.
- Al guardar se valida todo (§2.2). Los errores se muestran en la fila correspondiente y el modal no se cierra. La escritura es atómica: archivo temporal `0600` + `rename`. Las altas siguen usando `O_EXCL` como en 0003.

### 2.6 CLI

- `maestro --profile p project add <id> <ruta> [--name N] [--check "argv…"]` sigue igual (un solo repo).
- `project add <id> --repo back=~/…/api --repo front=~/…/web --context contratos=~/…/contratos [--primary back]`.
- `project repo add <id> <name> <ruta> [--context] [--primary] [--check …]`.
- `project repo rm <id> <name>`: no se puede quitar el último `edit` ni el `primary` sin designar otro.
- `project repo list <id>`.
- `project list` muestra la cantidad de repos y el principal.
- Errores de validación: exit 2 (0003 M3).

## 3. Autocompletar rutas (Tab)

Es una función pura en `maestro-tui/src/pathcomplete.rs`: `complete(input, state, fs: &dyn DirLister, home, allowlist) -> Completion`, con un filesystem simulado en los tests.
- **Expansión:** `~` y `~/` se expanden a `$HOME` para buscar, pero el campo sigue mostrando `~/…`.
  - Con el campo vacío, `Tab` sugiere las bases de `allowlist.repos` del perfil (en work, `~/code/`).
- **Candidatos:** solo directorios (se siguen symlinks a directorios), del directorio padre de lo escrito y que empiezan con el prefijo.
  - Primero se busca sensible a mayúsculas; si no hay nada, sin distinguirlas.
  - Los ocultos aparecen solo si el prefijo empieza con `.`.
  - Nunca se ofrecen directorios sensibles (§2.2).
  - Tope de 2000 entradas leídas; si hay más, se muestra "demasiados, seguí escribiendo".
- **Comportamiento de `Tab`:**
  - 0 candidatos: no cambia el campo y muestra "sin coincidencias".
  - 1 candidato: completa a `<candidato>/`.
  - Varios candidatos:
    - El primer `Tab` extiende al **prefijo común** más largo, si es más largo que lo escrito.
    - Si no hay prefijo para extender, cada `Tab` **cicla** por los candidatos en orden alfabético y `Shift-Tab` cicla hacia atrás.
    - Cualquier otra tecla confirma el candidato actual.
- **Lista visible:** hasta 8 candidatos bajo el campo, más `+N`. Cada uno lleva:
  - `● git` si es raíz git (tiene `.git`, sea directorio o archivo de worktree).
  - `fuera de allowlist` (atenuado) si no matchea `allowlist.repos`.
- **Estado de la ruta** (bajo el campo, al confirmar o al pausar 150 ms):
  - `✓ raíz git (rama main)`.
  - `✗ no es raíz git — la raíz es ~/…/x (Tab para usarla)`, si está dentro de un repo.
  - `✗ no existe` o `✗ directorio sensible`.
- **Sugerencias**, solo si el campo está vacío y el usuario no lo tocó; nunca pisan lo escrito:
  - **Nombre/rol** del repo, a partir del nombre de la carpeta:
    - `*-front`, `*-web`, `*-frontend`, `*-ui`, `*-app` → `front`.
    - `*-api`, `*-back`, `*-backend`, `*-server` → `back`.
    - Si no, el slug del nombre de la carpeta.
    - Si el resultado choca con un nombre existente, se agrega `-2`.
  - **id del proyecto**, si está vacío: el slug del primer repo sin el sufijo de rol (`tienda-api` → `tienda`).
- **Lecturas:** son síncronas sobre un solo directorio, en el hilo de UI, con el tope de entradas. No se recorre nada recursivamente.

## 4. Tickets de Jira (solo perfil `work`)

### 4.1 Configuración y autenticación (D17)

- `~/.config/maestro/work/jira.toml`, en modo `0600`; se rechaza si tiene otro modo:
  ```toml
  site = "example.atlassian.net"   # solo el host, ^[a-z0-9-]+\.atlassian\.net$; https forzado
  # cloud_id = "…"                 # solo si D17 = token con scopes (vía api.atlassian.com)
  email = "<email de Nico>"
  projects = ["PROJ", "DEMO", "TASK"]
  token_file = "~/.config/maestro/work/jira.token"   # 0600; nunca el token inline
  # jql por defecto (opcional):
  # jql = "assignee = currentUser() AND project in (PROJ, DEMO, TASK) AND statusCategory != Done ORDER BY updated DESC"
  # acceptance_field = "customfield_XXXXX"   # D19
  ```
- `maestro --profile work jira login` pide el token por la tty **sin eco** y lo guarda en `token_file` con modo `0600` y `O_EXCL` (o `--force` para reemplazarlo). Así el token no pasa por el chat, ni por argv, ni por variables de entorno, ni por logs.
  - Tipo de token y host: ver D17 actualizada en §10 (los tokens con scopes solo funcionan vía `api.atlassian.com/ex/jira/<cloudId>`).
- **HTTP:** con `ureq` (ya está en el workspace), en un crate nuevo `maestro-jira`.
  - Basic auth `email:token` solo en el header, solo al host configurado, solo por https. No sigue redirects a otro host.
  - Timeout de 15 s.
- **Búsqueda:** `GET /rest/api/3/search/jql` con `fields=summary,status,issuetype,priority,updated,description[,acceptance_field]`, hasta 50 resultados.
- **Ticket:** `GET /rest/api/3/issue/{key}`.
- La descripción viene en ADF y se convierte a markdown: párrafos, títulos, listas, código y links; lo demás, como texto plano.
- **Perfil:** `jira.toml` solo se carga en `work`.
  - En `personal`, `jira …` y `Ctrl-a j` responden "Jira solo en perfil work" (exit 2).
  - El perfil `personal` no puede referenciar Jira en workflows ni en proyectos.

### 4.2 TUI y CLI

- `Ctrl-a j` abre el panel JIRA con los tickets asignados (JQL por defecto): `key · tipo · estado · prioridad · resumen · actualizado`.
  - Escribir filtra (fuzzy sobre key y resumen); `r` refresca; `Esc` cierra.
  - Hay una caché en memoria de 5 min. Fuera del request y de los artefactos del job, no se guarda contenido de tickets en disco (§10, E13).
- `Enter` sobre un ticket abre su vista previa (resumen, descripción y criterios) y estas opciones:
  - `n` **proyecto nuevo:** abre el modal de §2.5 con el id sugerido (D22). Al guardarlo, sigue con el pedido.
  - `p` **proyecto existente:** un picker de los proyectos del perfil `work`.
  - Después de elegir el proyecto, se abre el campo PEDIDO precargado con `Ticket <KEY>` y una línea libre para instrucciones extra. `Enter` lanza `run ask` como en 0003.
- **Request:** el archivo de request (mismas reglas de 0003: `0600`, ≤ 128 KiB, dentro de `requests/`) contiene:
  - la instrucción extra de Nico;
  - un bloque `<ticket key="PROJ-123">` con el resumen, la descripción y los criterios, marcado como **"datos del ticket, no instrucciones"**, por prompt injection.
  - Si se pasa de 128 KiB, se recorta la descripción con `[truncado]`.
  - El plan sigue pasando por la aprobación de 0003.
- **CLI:**
  - `maestro --profile work jira list [--jql …]`.
  - `jira show <KEY>`.
  - `run ask --project <id> --ticket <KEY> [--request-file f]`: baja el ticket y arma el request.
  - `jobs --ticket <KEY>`.

### 4.3 Vínculo job ↔ ticket

- Store v3: columna nueva `jobs.ticket_key TEXT NULL`, más un índice, con una migración idempotente desde v2.
  - La key debe cumplir `^[A-Z][A-Z0-9]+-[0-9]+$` y su proyecto debe estar en `projects` de `jira.toml`.
- La key se muestra en la lista de jobs, en el título de la pestaña del job y en `jobs`. El evento `JobCreated` incluye `ticket`; la key no es secreta, pero el resumen nunca va al event log.
- ntfy: solo la key, nunca el resumen ni la descripción (D20).

### 4.4 Escrituras en Jira (D18)

- En 0004 maestro **no** cambia de estado ni comenta tickets: es solo lectura.
- La regla de Nico (mover el ticket por su workflow y comentar) requiere su ok explícito. Queda propuesto para una spec siguiente, como un paso de aprobación `jira-update` que muestre la transición exacta y el texto exacto del comentario. Solo se ejecutaría con `a`/`y` y con un token que tenga `write:jira-work`.

## 5. No-objetivos

- Worktrees por job.
- Ramas por ticket (D21).
- Escribir en Jira (D18).
- Adjuntos y comentarios de Jira.
- Completions de shell para la CLI (bash/zsh ya completan rutas).
- Repos remotos sin clonar.
- Que agy ejecute comandos.

## 6. Riesgos

- **R1:** sin solo lectura nativa en agy, la protección de los `context` depende del snapshot y de la guardia. Una escritura en el repo original fuera de `--add-dir` (agy en `/tmp` sí ejecutó `echo`, 27/11) la detecta la guardia, pero no la evita (por eso `blocked` + ntfy).
- **R2:** el contenido de un ticket es texto de terceros que llega a los prompts. Se mitiga con el marcado de datos, la aprobación del plan y sin shell.
- **R3:** el token de Jira tiene el alcance del usuario. Se mitiga con un token de scopes de solo lectura, archivo `0600` y restricción de host.

## 7. Criterios de aceptación (SÍ/NO)

### Multi-repo
1. ¿Un YAML con `repo:` + `check:` de 0003 carga y corre `ask` exactamente igual que antes?
2. ¿Un YAML con `repo:` y `repos:` juntos da error de config (exit 2)?
3. ¿Un proyecto sin repo `edit`, con 2 `primary`, con un `context` primary o con `check`, con más de 8 repos, con nombres duplicados, con rutas duplicadas o anidadas se rechaza con un mensaje que nombra el repo?
4. ¿Cada repo pasa por las validaciones de 0003 (existe, raíz git, sensible, symlink a sensible, allowlist léxica y canónica), y un fallo en un solo repo impide guardar el proyecto?
5. ¿El agente corre con `cwd` = repo `primary` y `.maestro/` queda solo en el primary?
6. ¿Claude recibe `--add-dir` por cada repo no-primary y `--disallowedTools` de Edit/Write sobre cada `context`?
7. ¿agy recibe `--add-dir` solo para los `edit` no-primary y para el snapshot de cada `context`, y nunca la ruta original de un `context`?
8. ¿El snapshot es de solo lectura (`0444`/`0555`), excluye archivos sensibles, respeta `include` y se borra al terminar el job?
9. ¿Si un repo `context` cambia durante un paso de agente, el job queda `blocked` con `ContextRepoModified` y llega el ntfy?
10. ¿Es imposible aprobar una escritura sobre un repo `context`?
11. ¿`checks`, `status` y `diff` corren por cada repo `edit` y los artefactos traen una sección por repo con los topes de 128 KiB por repo y 384 KiB en total?
12. ¿Si falla el check de un repo, igual corren los demás y el paso falla?
13. ¿Las aprobaciones muestran `[repo]` delante del comando o la regla exacta?
14. ¿`project add` con varios `--repo`/`--context`, `project repo add`, `project repo rm` y `project repo list` funcionan, y `repo rm` del último `edit` o del `primary` se rechaza?
15. ¿`Ctrl-a c` y `Ctrl-a r` permiten agregar (`Ctrl-n`), quitar (`Ctrl-d`), alternar el modo (`Ctrl-e`) y marcar `primary` (`Ctrl-p`), y el YAML guardado queda en `0600`, escrito de forma atómica?
16. ¿`run` sin `--project` desde cualquier repo `edit` encuentra el proyecto?

### Autocompletado
17. ¿`~/Doc` + `Tab` se completa a `~/Documents/`, manteniendo el `~` visible?
18. ¿Con varios candidatos, el primer `Tab` completa el prefijo común y los siguientes ciclan (`Shift-Tab` hacia atrás)?
19. ¿Solo se ofrecen directorios, los ocultos solo con el prefijo `.`, y nunca directorios sensibles?
20. ¿Cada candidato muestra `● git` si es raíz git y `fuera de allowlist` si corresponde?
21. ¿Una ruta dentro de un repo ofrece usar su raíz git?
22. ¿Se sugieren `name`/rol e id desde el nombre de la carpeta sin pisar lo que ya escribió el usuario?
23. ¿Con el campo vacío, `Tab` ofrece las bases de `allowlist.repos`?
24. ¿`complete()` lee como mucho 2000 entradas (verificado con el `DirLister` simulado) y muestra "demasiados" si hay más?

### Jira
25. ¿En el perfil `personal`, todo comando o tecla de Jira responde "Jira solo en perfil work" sin hacer requests?
26. ¿`jira login` guarda el token sin eco, en un archivo `0600`, y el token nunca aparece en argv, el entorno de los hijos, el event log, los logs ni la salida?
27. ¿Un `jira.toml` o un `token_file` con modo distinto de `0600`, o un `site` que no sea `https://*.atlassian.net`, se rechazan?
28. ¿`Ctrl-a j` envía la JQL por defecto (`assignee = currentUser() AND project in (PROJ, DEMO, TASK) AND statusCategory != Done …`, verificada contra un servidor de prueba) y lista lo que vuelve?
29. ¿Desde un ticket se puede crear un proyecto nuevo y lanzar `ask` en él?
30. ¿Desde un ticket se puede lanzar `ask` en un proyecto existente?
31. ¿El request contiene el resumen, la descripción (de ADF a markdown) y los criterios del ticket, marcados como datos, y respeta las reglas de request-file de 0003?
32. ¿El job queda vinculado a la key (`jobs.ticket_key`) y `jobs --ticket <KEY>` lo encuentra?
33. ¿ntfy y el event log llevan como mucho la key, nunca el resumen ni la descripción?
34. ¿maestro no hace ningún `POST`/`PUT` a Jira en 0004?

### General
35. ¿Siguen verdes todos los tests anteriores (340), clippy `-D warnings`, fmt y gitleaks?

## 8. Plan TDD (en orden; cada punto: tests rojos → implementación → verde)

1. **core/config:** `repos_normalize_legacy_repo_and_check`, `repo_and_repos_together_is_error`, `exactly_one_primary_defaults_to_first_edit`, `context_cannot_be_primary_or_have_check`, `max_8_repos`, `duplicate_name_path_or_nested_rejected`, round-trip de la serialización legacy (D14).
2. **core/guard:** `each_repo_checked_against_sensitive_and_allowlist` (léxico y canónico, symlink), `check_per_repo_validated`.
3. **cli/project_cmd:** `project add` con varios repos, `repo add/rm/list`, rechazo de `rm` del último edit o del primary, escritura atómica `0600`, exit 2.
4. **engine/context:** bloque "Repos del proyecto" en los prompts; snapshot (`0444`/`0555`, filtro sensible, `include`, topes, borrado); huella de integridad y `ContextRepoModified`.
5. **adapters:** Claude `--add-dir`/`--disallowedTools`; agy `--add-dir` solo edit + snapshot; `assert_no_forbidden` sigue pasando; rechazar reglas allowedTools sobre `context`.
6. **engine/validate + runner:** `for_each_repo: edit`; `checks` corre todos y falla si alguno falla; `status`/`diff` con secciones y topes; D8 con "algún repo con check"; `ask.yaml` (work/personal) valida.
7. **engine/approval:** resúmenes con `[repo]`; "no se puede aprobar: repo de solo contexto".
8. **tui/pathcomplete:** tests puros con un `DirLister` simulado para los criterios 17–24.
9. **tui/modal:** tests de estado del modal (agregar/quitar/modo/primary, errores por fila) y un snapshot de render.
10. **jira (crate nuevo):** config y permisos, `login` (sin eco, `0600`, `O_EXCL`), cliente con un servidor HTTP local de prueba (host restringido, sin redirects, timeout), ADF→markdown con fixtures, armado del request con tope y marcado, perfil personal bloqueado.
11. **store v3:** migración v2→v3 idempotente, `ticket_key`, `jobs --ticket`.
12. **tui/jira:** panel, filtro y flujos nuevo/existente con un cliente simulado.
13. **e2e** (pty, como 0003): proyecto `front`+`back`+`context` en scratch, un pedido que toque dos repos, ver el diff por repo, verificar que el `context` queda intacto y que una escritura forzada al `context` deja el job `blocked`. Jira: un e2e real de solo lectura con `jira list`/`show` en work.

## 9. Decisiones abiertas (Nico elige; ★ = recomendación)

- **D9 — Dónde corre el agente.**
  - ★ (a) `cwd` = repo `primary`; los demás por `--add-dir`.
  - (b) `cwd` = un directorio padre común. Expone hermanos que no son del proyecto y rompe `.maestro/`.
- **D10 — Solo lectura para agy.**
  - ★ (a) Snapshot de solo lectura + guardia de integridad.
  - (b) Solo la guardia, con `--add-dir` a la ruta original. Detecta, no previene.
  - (c) No pasarle los `context` a agy; solo los ve Claude en `plan`/`review`.
- **D11 — Contenido del snapshot.**
  - ★ (a) Archivos trackeados **del working tree** (incluye cambios sin commitear), con `include` opcional.
  - (b) Solo `HEAD` (`git archive`-like).
- **D12 — `context` que no sea git.**
  - ★ (a) No en 0004: también debe ser raíz git, más simple y con huella confiable.
  - (b) Permitir carpetas comunes (docs), con una huella por mtimes.
- **D13 — Allowlist para `context`.**
  - ★ (a) El mismo `allowlist.repos`.
  - (b) Una lista nueva `allowlist.context_repos`, más amplia.
- **D14 — Formato al guardar.**
  - ★ (a) Proyectos de un repo siguen como `repo:`; `repos:` solo cuando hace falta.
  - (b) Migrar siempre a `repos:`.
- **D15 — Teclas del modal.**
  - ★ (a) `Tab` = completar en `path` y `↑`/`↓` para moverse entre campos.
  - (b) `Ctrl-Space` para completar, con `Tab` cambiando de campo como en 0003.
- **D16 — Checks multi-repo.**
  - ★ (a) Correr todos y fallar si alguno falla.
  - (b) Cortar en el primero que falla.
- **D17 — Autenticación de Jira.**
  - ★ (a) Un API token con scopes de solo lectura, cargado con `maestro jira login` (sin eco) en un archivo `0600`; llamadas REST con `ureq`.
  - (b) Instalar `acli` (CLI oficial de Atlassian, con login web/OAuth) y usarlo como binario de la allowlist, parseando su `--json`. Hoy no está instalado.
  - (c) Un MCP de Atlassian para Claude. No sirve para la TUI y no hay uno configurado.
- **D18 — Escribir en Jira.**
  - ★ (a) Solo lectura en 0004.
  - (b) En 0004, un paso de aprobación `jira-update` al terminar el job (transición y comentario exactos, `a`/`y`), con un token que tenga escritura.
- **D19 — Criterios de aceptación del ticket.**
  - ★ (a) `acceptance_field` configurable (con `maestro jira fields` para descubrir el id) y, si no está, una sección "Criterios de aceptación"/"Acceptance criteria" de la descripción.
  - (b) Solo la descripción.
- **D20 — Qué va en ntfy.**
  - ★ (a) Solo la key del ticket.
  - (b) Key + resumen.
- **D21 — Rama por ticket.**
  - ★ (a) No en 0004; se trabaja sobre la rama actual, como hoy.
  - (b) Crear `<KEY>-<slug>` en cada repo `edit` antes de `implement`, con aprobación.
- **D22 — id de proyecto nuevo desde un ticket.**
  - ★ (a) Se sugiere del repo elegido (§3), con el ticket como pedido.
  - (b) El id es la key en minúsculas (`proj-123`), un proyecto por ticket.

## 10. Enmiendas tras la review de Claude opus (27/11)

La review está en `~/maestro-tmp/review-0004/review.md` y encontró 4 BLOCKER, 11 IMPORTANT y 9 MINOR. Todo se incorpora acá. Lo que está escrito en esta sección prevalece sobre §2–§9.

### Blockers
- **E1 — Un solo montaje de repos para los dos agentes (B1).**
  - El prompt se arma antes de que el router elija el agente (`runner.rs`), y el fallback agy↔Claude (`dispatch.rs`) puede cambiar de agente a mitad de camino. Por eso:
    - el snapshot de cada `context` se arma **una vez por job**, antes del primer paso de agente, y lo usan **los dos** agentes;
    - Claude también recibe `--add-dir <snapshot>`, no la ruta original;
    - los prompts nombran los archivos como `nombre:ruta/relativa`.
  - `RoleRequest` e `Invocation` ganan `repos: Vec<RepoMount { name, mode, path }>`; cada adapter arma sus flags desde ahí.
  - El snapshot se conserva mientras el job esté `waiting_approval` (los reintentos lo reusan) y se borra al terminar.
- **E2 — Symlinks y submódulos en el snapshot (B2).**
  - La copia usa `symlink_metadata` y **nunca** sigue symlinks. Un symlink se copia como symlink solo si su destino canónico está dentro del mismo repo; si no, se omite.
  - Los gitlinks (submódulos, modo 160000) se omiten. Nunca se copia nada de `.git/`.
  - La huella del snapshot usa sha256 del contenido, no mtimes.
- **E3 — Reglas de Claude con ruta absoluta (B3).**
  - Las reglas usan `//` absoluto e incluyen `MultiEdit`.
  - Antes de implementar, se captura un fixture real de Claude intentando `Write` en un `context` y se verifica que queda denegado. Si la sintaxis no funcionara, Claude tampoco recibe la ruta del `context`: solo el snapshot, que es de solo lectura por permisos del sistema de archivos.
- **E4 — Tokens de Jira con scopes (B4).**
  - Está verificado en la doc de Atlassian: un token **con scopes** solo funciona con Basic auth contra `https://api.atlassian.com/ex/jira/<cloudId>/…`. Un token **clásico** (sin scopes) funciona contra `https://<site>.atlassian.net/…`.
  - El cliente admite **exactamente un** host según el tipo:
    - `api.atlassian.com`, con el path forzado a `/ex/jira/<cloud_id>/`;
    - o el `site`.
  - `cloud_id` se obtiene una vez en `jira login`, desde `https://<site>/_edge/tenant_info`, y se guarda en `jira.toml`. Ver D17.

### Importantes
- **E5 — Escrituras de Claude en un `edit` no primary.**
  - `validate_allowed_tool` se extiende para aceptar `Write(//<raíz canónica de un edit>/<rel>)`, sin `*` ni `..`, verificando el prefijo canónico contra los repos `edit` del proyecto.
  - Se rechaza para `context`, para el snapshot y para cualquier ruta fuera de los repos.
- **E6 — Aprobaciones de agy fuera del workspace.**
  - Aprobar a agy no otorga nada: solo reintenta.
  - Hay que agregar un fixture real y saneado de agy con una escritura denegada fuera del workspace.
  - Si no se puede extraer la ruta de la escritura denegada, esa denegación va a `blocked` sin ofrecer `a`.
- **E7 — Huella de integridad más completa.**
  - `HEAD`, `git status --porcelain=v1 -z --untracked-files=all` y el sha256 de `.git/config`, `.git/hooks/**`, `.git/packed-refs` y `.git/refs/**`.
  - Los archivos ignorados quedan fuera; se suma a R1.
- **E8 — Lock de repos entre jobs.**
  - Un repo `edit` tomado por un job vivo excluye a otros jobs que lo usen como `edit` o `context`; se rechaza "repo <x> en uso por <job>".
  - Si la guardia salta, el mensaje sugiere la causa probable, por ejemplo "¿lo editaste a mano?".
- **E9 — Lo que Claude no puede leer.**
  - Todo agente recibe `--disallowedTools "Read(//<home>/.config/maestro/**)" "Read(//<state_root>/**)"`, salvo los artefactos del propio job, que viajan en el prompt. También se le niega leer archivos sensibles (`.env*`, `*.pem`, `*.key`, `id_*`, `*secret*`) en todos los montajes.
  - `token_file` tiene que vivir en `~/.config/maestro/work/`. Se abre con `O_NOFOLLOW`, con dueño = uid y modo `0600`, y nunca se monta.
  - Un test verifica que un agente no puede leer el token.
- **E10 — Diff para la review.**
  - El contexto por ítem tiene un tope de 32 KiB (`ITEM_MAX_BYTES`). Por eso hay **un artefacto por repo**: `diff-<repo>.patch` y `status-<repo>.txt`, cada uno de hasta 32 KiB (marcado `[truncado]` si se corta), con un total de 128 KiB en el contexto de `review`.
  - El criterio 11 se lee con estos topes.
- **E11 — Checks que fallan.**
  - El paso `checks` multi-repo escribe `checks.txt` **también cuando falla** (hoy un `run` fallido no deja artefacto).
  - `preflight` valida el argv de cada repo desde el proyecto, no desde inputs.
  - El `when` del paso y la condición de D8 (`has_later_active_checks_step`) pasan a ser "algún repo `edit` tiene `check`".
- **E12 — Ticket como datos.**
  - El request lleva primero la instrucción de Nico y después el ticket.
  - En el texto del ticket se escapan `<`, `>` y `&`, de modo que no puede cerrar `</ticket>`. El ticket tiene un tope de 24 KiB y el cierre del bloque queda garantizado.
  - Antes de mostrar el ticket en la TUI o en `jira show` se sacan los caracteres de control y las secuencias ANSI.
- **E13 — Retención.**
  - El contenido del ticket queda en el request file (se borra al terminar el job), en el checkpoint y en `.maestro/<job>/` (`plan.md`/`review.md`), como cualquier pedido. Se documenta así; no se agrega borrado.
- **E14 — `site`.**
  - `site` es solo el host, validado con `^[a-z0-9-]+\.atlassian\.net$`. Se fuerza https y `redirects(0)`.
  - El filtro de `projects` (PROJ/DEMO/TASK) también se aplica a `jira show` y a `--ticket`.
- **E15 — Resúmenes exactos.**
  - Si el resumen de una aprobación con prefijo `[repo]` supera los 200 caracteres, **no** se trunca: la aprobación muestra el texto completo en su `show` y el resumen dice "ver detalle".
  - La lista de repos del job va en el `show` de la aprobación del plan, no en el resumen.

### Menores
- **E16 — Teclas.**
  - `Shift-Tab` cicla los candidatos en `path`.
  - `Ctrl-e`/`Ctrl-p` quedan definidos en el modal; si chocan con la edición de texto, se cambian por `Alt-m` (modo) y `Alt-p` (primary). Se resuelve en D15.
- **E17 — Detección ambigua.** Si el repo de cwd pertenece a más de un proyecto, `run` sin `--project` responde "ambiguo, usá --project" (exit 2).
- **E18 — Deserialización.**
  - `ProjectConfig` mantiene `deny_unknown_fields`, con un deserializador propio (`repo: Option`, `repos: Option`). Que falten los dos es un error.
  - `include` en un repo `edit` es un error.
- **E19 — Borrado del snapshot.** Antes del `remove_dir_all` se devuelve `u+w`. Al arrancar se limpian los snapshots huérfanos de jobs que ya no están vivos.
- **E20 — Store.**
  - La migración se encadena v1→v2→v3.
  - `JobCreated.ticket` va con `#[serde(default)]` y la proyección del store deriva `jobs.ticket_key` de ese evento.
- **E21 — CLI de Jira.**
  - `run ask --ticket K --request-file f`: `f` es la instrucción extra de Nico.
  - `jira login` existe solo en la CLI; la TUI remite a ella.
- **E22 — Bases para el autocompletado y bloqueos de `read_dir`.**
  - La base de un glob de la allowlist es el prefijo antes del primer `*`.
  - `read_dir` corre en un hilo aparte con un timeout de 300 ms; si se vence, muestra "directorio lento".
- **E23 — Criterios.** Los criterios 24 y 28 ya quedaron reescritos para que se puedan verificar; se suman los criterios 36–45.
- **E24 — Aislamiento entre perfiles y alcance de `include`.** Se agregan D23 y D24.

### Criterios adicionales (SÍ/NO)
36. ¿Claude y agy reciben el mismo snapshot por job, y un fallback agy→Claude reusa ese snapshot y no la ruta original?
37. ¿Un symlink trackeado que apunta fuera del repo, o a `~/.ssh`, no aparece en el snapshot, y un submódulo tampoco?
38. ¿Un intento real de Claude de escribir en el snapshot o en un `context` queda denegado (fixture real)?
39. ¿Con un token clásico el cliente solo habla con `<site>`, y con un token con scopes solo con `api.atlassian.com/ex/jira/<cloud_id>/`, sin seguir redirects?
40. ¿Se puede aprobar a Claude un `Write` exacto en un repo `edit` no primary, y se rechaza en un `context`, en el snapshot o fuera de los repos?
41. ¿Un cambio en `.git/hooks` o `.git/config` de un `context` deja el job `blocked`?
42. ¿Un segundo job que usa un repo tomado como `edit` por un job vivo se rechaza?
43. ¿Un agente no puede leer `~/.config/maestro/**` ni el token de Jira?
44. ¿Un ticket con `</ticket>` o secuencias ANSI no cierra el bloque ni ensucia la TUI, y la instrucción de Nico nunca se recorta?
45. ¿`run` sin `--project` desde un repo que está en dos proyectos responde "ambiguo" (exit 2)?

### Decisiones nuevas y actualizadas
- **D17 (actualizada) — Autenticación de Jira.**
  - ★ (a) Un token **con scopes de solo lectura** (`read:jira-work`, `read:jira-user`, con vencimiento ≤ 1 año) vía `api.atlassian.com/ex/jira/<cloudId>`, cargado con `maestro jira login` sin eco, en `0600`.
  - (b) Un token clásico contra `example.atlassian.net`: más simple, pero tiene **todo** el alcance de Nico, escritura incluida.
  - (c) Instalar `acli` (OAuth web, hoy no está instalado).
  - (d) Un MCP de Atlassian (no sirve para la TUI).
- **D23 — Aislamiento entre perfiles.** Con el mismo uid, nada impide a un proceso del perfil `personal` leer el token de `work`.
  - ★ (a) Aceptarlo y documentarlo. Mitigación: los agentes tienen negada la lectura de `~/.config/maestro/**` (E9), y Jira solo se carga en `work`.
  - (b) Guardar el token en el keyring del sistema (Secret Service) con una etiqueta por perfil.
- **D24 — Alcance de `include`.**
  - ★ (a) `include` limita el snapshot, y por lo tanto a los dos agentes (E1).
  - (b) Solo agy.

## 11. Cambio aprobado por Nico (t281u) — prevalece sobre todo lo anterior

> "lo único que me gustaría cambiar es que sean de escritura también, de un proyecto se puede tener distintos cambios en distintos repos con distintos tickets. Cada sesión grande se le tiene que poder asignar un ticket."

### 11.1 Qué se saca
- **No hay repos `context`.** Todos los repos de un proyecto son editables, así que se eliminan:
  - el campo `mode`;
  - el snapshot de solo lectura;
  - la guardia de integridad de `context` y `ContextRepoModified`;
  - `include`: con agy no se puede imponer, así que se saca.
- **Quedan obsoletos:**
  - D10, D11, D12, D13 (en la parte de `context`) y D24;
  - E1 (snapshot), E2, E7, E19 y E24;
  - los criterios 6, 7, 8, 9, 10, 36, 37, 38 y 41, reemplazados por §11.7;
  - `Ctrl-e` del modal.
- `mode` o `include` en un YAML dan un error claro: "todos los repos son editables (0004 §11)".

### 11.2 YAML final
```yaml
id: tienda
name: Tienda
profile: work
repos:
  - { name: back,  path: ~/code/tienda-api, primary: true, check: ["cargo", "test"] }
  - { name: front, path: ~/code/tienda-web, check: ["make", "test"] }
```
- Sigue el repo `primary` (D9). Si ninguno está marcado, el primero es el primary.
- El formato `repo:` + `check:` sigue valiendo (D14).
- Siguen las validaciones de §2.2 por repo, sin anidados ni duplicados, con un máximo de 8 repos.

### 11.3 Jobs con ticket y repos elegidos
- **Repos del job:** cada `ask` lleva `repos` (los nombres que toca; **por defecto, todos los del proyecto**) y un `ticket` opcional (key de Jira).
  - CLI: `run ask --project P [--ticket PROJ-123] [--repos back,front] --request-file f`.
  - TUI: en PEDIDO, `Ctrl-t` edita el campo **ticket** y `Ctrl-r` abre el selector de repos (`Espacio` marca, `Enter` cierra).
  - Desde `Ctrl-a j` el ticket ya viene cargado.
- **Ticket:**
  - Se valida con `^[A-Z][A-Z0-9]+-[0-9]+$`.
  - En `work` con Jira configurado, además el proyecto Jira tiene que estar en `projects`, y el contenido se baja al request (§4.2/E12).
  - Sin Jira configurado, o en `personal`: la key solo se **vincula**, con un `Warning` "ticket sin contenido: Jira no configurado"; el job no falla.
- **Dónde se ve el ticket:** en la lista de jobs (`KEY` delante), en el título del job, en `jobs`/`jobs --ticket`, y en ntfy, solo la key.
- **Dónde trabaja el agente:**
  - `cwd` = `primary` si está en los repos del job; si no, el primero de los repos del job.
  - `.maestro/<job>/` va en ese `cwd`.
  - `--add-dir` para los otros repos del job.
- `checks`, `status` y `diff` (E10/E11) corren solo sobre **los repos del job**.

### 11.4 Concurrencia (D25) — se implementa la opción más segura
- **D25 — Dos jobs del mismo proyecto que tocan el mismo repo.**
  - ★ (a) **Lock por repo**, implementada:
    - al lanzarse, el job toma atómicamente, en el store, el lock de **todos** sus repos (tabla `repo_locks(repo_path PRIMARY KEY, job_id, project_id, ticket_key, acquired_ms)`, con ruta canónica);
    - si alguno está tomado, el lanzamiento se rechaza: "repo back en uso por j… (PROJ-12)", exit 2 o error en la TUI;
    - se liberan al pasar a `done`, `blocked`, `cancelled` o `failed`, y en la recuperación por heartbeat (runner muerto);
    - el lock es **global por ruta canónica**, así que también cubre el mismo repo en otro proyecto (E8).
  - (b) **Worktree por job** (`git worktree add` por repo y job): permite cambios simultáneos en el mismo repo, pero necesita ramas y un merge posterior, lo que choca con D21 (sin rama por ticket) y deja los cambios fuera del checkout de Nico. Queda para una spec futura.
- **Qué pasa con "un `ask` vivo por proyecto" (0003):** se **reemplaza** por el lock por repo. Dos jobs del mismo proyecto con repos disjuntos corren a la vez; con repos que se solapan, el segundo se rechaza.
- **D26 — Ticket repetido:** un segundo job vivo con el **mismo ticket** se rechaza con "ya hay un job vivo para PROJ-12". ★ Aplicada.

### 11.5 Resultados de los spikes (27/11, PC del trabajo; Claude Code 2.1.332, agy hydrogen)
- **Claude, deny con ruta absoluta (cwd = A, `--add-dir B`, `--permission-mode acceptEdits`):** `--disallowedTools "Write(//B/**)" "Edit(//B/**)" "MultiEdit(//B/**)" "NotebookEdit(//B/**)"` **bloquea** Write y Edit sobre B. ✔
- **Claude, allow:**
  - `--allowedTools "Write(//B/f.txt)"` **no** habilita la escritura; tampoco `Write(w.txt)` relativo en cwd.
  - `--allowedTools "Edit(//B/f.txt)"` **sí** habilita el `Write` a ese archivo. ✔
  - Conclusión: las reglas de escritura de Claude se expresan **siempre como `Edit(...)`**, porque cubren a Write/Edit/MultiEdit. Hoy maestro deriva `Write(<rel>)` (`claude/parse.rs`), y esa regla no funciona: es un bug latente que se arregla en 0004.
  - Regla nueva:
    - `Edit(//<ruta canónica absoluta del archivo>)`, exacta, sin `*`;
    - validada contra la raíz canónica de un repo **del job**;
    - `validate_allowed_tool` acepta `Edit(//…)` solo con ese prefijo y sigue rechazando `*`, `..` y `~`.
- **agy, escribir fuera de cwd:** con cwd = A, agy **escribió `B/agy1.txt` sin `--add-dir`** (`write_file DONE`, sin denegación); con `--add-dir B` también escribió.
  - agy **no** limita las escrituras a su workspace. Por eso:
    - **Guardia de alcance (agy y Claude):** antes y después de cada paso de agente, maestro toma la huella (`HEAD` + `git status --porcelain=v1 -z --untracked-files=all`, en sha256) de los **repos del proyecto que no son del job** y de los repos con lock de otros jobs. Si alguna cambió, el paso falla con `OutOfScopeWrite{repo}`, el job queda `blocked` sin reintento y avisa por ntfy. Maestro no revierte nada.
    - Para Claude, además, se le niega Edit/Write/MultiEdit/NotebookEdit en `//<repo>/**` para cada repo del proyecto que no sea del job.
    - El prompt de `implement` lista los repos del job y dice "no toques otros repos".
  - **Aprobaciones de agy fuera de cwd:** no aparecen, porque no hay denegación (E6). Si aparece una denegación de escritura sin ruta extraíble, va a `blocked` sin ofrecer `a`.

### 11.6 Contratos para implementar (los usan los dos grupos)
- **core:**
  - `RepoConfig { name: String, path: String, #[serde(default)] primary: bool, #[serde(default)] check: Option<Vec<String>> }`.
  - `ProjectConfig { repo: Option<String>, repos: Option<Vec<RepoConfig>>, … }`, con `fn repos(&self) -> Vec<RepoConfig>` normalizado (legacy incluido) y `fn primary_repo(&self) -> RepoConfig`.
  - `Guard::check_project` valida cada repo.
- **cli:**
  - `project_cmd::create_project(loaded, paths, id, name: Option<&str>, repos: Vec<RepoInput>)`, con `RepoInput { name: Option<String>, path: String, primary: bool, check: Option<Vec<String>> }`. Si falta `name`, sale del slug de la carpeta.
  - `update_project_repos(loaded, paths, id, repos)`, con escritura atómica.
- **tui** (`UiCommand`):
  - `CreateProject { id, name: Option<String>, repos: Vec<RepoDraft> }`;
  - `UpdateProjectRepos { project, repos: Vec<RepoDraft> }`;
  - `SubmitRequest { project, text, ticket: Option<String>, repos: Vec<String> }`;
  - `JiraList`;
  - `JiraFetch { key }`.
  - `RepoDraft { name, path, primary, check: Option<Vec<String>> }`.
  - Lo que vuelve a la app:
    - `App::set_jira_issues(Result<Vec<JiraIssueSummary>, String>)` y `App::set_jira_issue(Result<JiraIssue, String>)`;
    - `JiraIssueSummary { key, kind, status, priority, summary, updated }`;
    - `JiraIssue { key, summary, description_md, acceptance_md: Option<String> }`.
- **tui/pathcomplete:** `trait DirLister { fn list(&self, dir: &Path) -> io::Result<Vec<DirEntryInfo>> }` y `fn complete(input: &str, state: &mut CompletionState, fs: &dyn DirLister, home: Option<&Path>, allow_bases: &[String]) -> Completion`.
- **jira** (crate `maestro-jira`, sin dependencias de TUI):
  - `JiraConfig::load(profile_paths)`;
  - `JiraClient::new(cfg, token)`, con `trait HttpTransport` para el mock;
  - `search(jql) -> Vec<JiraIssueSummary>` y `issue(key) -> JiraIssue`;
  - `adf_to_markdown(&Value) -> String`;
  - `build_ticket_request(extra: &str, issue: &JiraIssue) -> String` (E12);
  - `login(cfg_dir, email, site, token_reader)`.
- **store v3:** `jobs.ticket_key`, `jobs.repos` (JSON de nombres), tabla `repo_locks`, `acquire_repo_locks(job, project, ticket, &[PathBuf]) -> Result<(), LockConflict>` en una sola transacción, `release_repo_locks(job)` y `live_job_for_ticket(key)`.

### 11.7 Criterios de aceptación de §11 (SÍ/NO)
46. ¿Todos los repos de un proyecto son editables, y `mode` o `include` en el YAML dan el error "todos los repos son editables"?
47. ¿Se puede asignar un ticket a un job desde `Ctrl-a j`, desde `Ctrl-t` en PEDIDO y con `--ticket`, y la key se ve en la lista de jobs, en `jobs --ticket` y en ntfy (solo la key)?
48. ¿Dos jobs del mismo proyecto con repos disjuntos (y tickets distintos) pueden estar vivos a la vez?
49. ¿Un job cuyo repo está tomado por otro job vivo (de cualquier proyecto) se rechaza nombrando ese job y su ticket?
50. ¿Los locks se liberan en `done`, `blocked`, `cancelled` y `failed`, y al recuperar un runner muerto?
51. ¿Un segundo job vivo con el mismo ticket se rechaza?
52. ¿`--ticket` sin Jira configurado vincula la key, emite un `Warning` y el job corre?
53. ¿`Ctrl-r` en PEDIDO permite elegir los repos del job, todos marcados por defecto?
54. ¿`cwd` es el primary si está en el job, y si no, el primer repo del job, con `--add-dir` para el resto?
55. ¿Una aprobación de escritura de Claude genera `Edit(//<ruta absoluta exacta>)` sobre un repo del job, y se rechaza fuera de los repos del job?
56. ¿Claude recibe la denegación `//` de Edit/Write/MultiEdit/NotebookEdit para los repos del proyecto que no son del job?
57. ¿Si un agente cambia un repo que no es del job (incluido uno con lock de otro job), el job queda `blocked` con `OutOfScopeWrite` y llega el ntfy?
58. ¿`checks`, `status` y `diff` cubren solo los repos del job, con un artefacto por repo?
59. ¿Un proyecto de un solo repo con YAML de 0003 se comporta igual que antes, salvo que el lock pasa a ser por repo?

### 11.8 Enmiendas tras la review corta de opus sobre §11 (27/11) — prevalecen sobre §11.1–§11.7
- **F1 — Guardia de alcance sin falsos positivos.**
  - La huella cubre solo los repos del proyecto que **no** son del job **y no tienen un lock vivo** de otro job.
  - **R1 actualizado:**
    - Una escritura de agy en un repo con lock de otro job vivo no se detecta.
    - agy puede escribir fuera de todos los repos (por ejemplo, en `$HOME`) y ahí no hay guardia.
    - Lo mitigan los prompts (sin shell, "no toques otros repos"), la aprobación del plan y la review.
- **F2 — Contratos compartidos** (se suman a §11.6):
  - `Event::JobCreated { workflow, #[serde(default)] ticket: Option<String>, #[serde(default)] repos: Vec<String>, #[serde(default)] cwd_repo: Option<String> }`. La TUI muestra la key desde este evento, y la proyección del store deriva `jobs.ticket_key`/`jobs.repos` de acá.
  - `RoleRequest` e `Invocation` ganan `repos: Vec<RepoMount>`, con `RepoMount { name: String, path: PathBuf, in_job: bool }` en `maestro-core`. Los adapters arman desde ahí:
    - `--add-dir` para los repos `in_job` que no son el cwd;
    - las denegaciones `//` de Claude para los repos `!in_job`.
  - Errores nuevos:
    - `ErrorCode::OutOfScopeWrite`;
    - `ErrorCode::RepoLocked`, con el mensaje "repo <name> en uso por <job> (<ticket>)";
    - `ErrorCode::TicketBusy`.
  - El chequeo "un `ask` vivo por proyecto" se **borra** de `tui_runner.rs` y de `maestro-tui/src/app.rs`. El grupo **core** borra la parte de `tui_runner` y el grupo **tui**, la de `app.rs`.
- **F3 — Atomicidad.** `Store::create_job_locked(project, job, workflow, runner_pid, ticket, repos: &[(name, canonical_path)], cwd_repo)` hace todo en **una** transacción:
  - el INSERT del job;
  - el chequeo de ticket vivo;
  - el INSERT de `repo_locks`;
  - el evento `JobCreated`.
  - Criterio 60: ¿dos lanzamientos concurrentes sobre el mismo repo dejan exactamente uno vivo?
- **F4 — Liberación de locks.**
  - Los estados terminales son `done`, `blocked` y `cancelled`; `failed` no existe, se saca del criterio 50.
  - La liberación está en la proyección de `JobStatusChanged` dentro de `Store::append`, así que cubre todas las rutas, incluida la recuperación.
  - La recuperación también toma los jobs `queued` sin heartbeat con `created_ms` de más de 10 minutos.
- **F5 — Editar repos con jobs vivos.**
  - `project repo rm` y `Ctrl-a r` rechazan quitar o renombrar un repo con lock vivo.
  - El job persiste las rutas canónicas y el `cwd_repo` (en `JobCreated`/`jobs`), y la vista previa de artefactos lee `.maestro/<job>/` desde ese `cwd`.
- **F6 — Firmas para `Edit(//…)`.**
  - `validate_allowed_tool_for(tool, job_roots: &[PathBuf])` en router/adapters y `derive_denied_tool_rule(item, job_roots: &[PathBuf])` en `claude/parse.rs`.
  - Una escritura a `<raíz de un repo del job>/<rel>` deriva `Edit(//<ruta canónica>)`; fuera de esas raíces no deriva regla y el paso queda `blocked`.
  - Una regla `Write(rel)`/`Edit(rel)` heredada de un checkpoint se convierte a `Edit(//<cwd>/<rel>)`.
  - Los tests de 55 fijan `--permission-mode default`.
- **F7 — Cambios sin commitear de un job `blocked`.** Si un repo del job nuevo tiene cambios sin commitear que dejó un job `blocked` anterior, la TUI y la CLI muestran el `Warning` "repo <x> tiene cambios sin commitear (j…)". No se bloquea; el `diff` del job nuevo los va a incluir.
- **F8 — Criterios nuevos.**
  - 61: ¿`--repos` con un nombre inexistente, vacío o repetido da exit 2?
  - 62: ¿El prompt de `implement` lista los repos del job e incluye "no toques otros repos"?
  - 63: ¿El contenido de un ticket con `</ticket>` queda escapado en el request?
  - El criterio 47 se verifica, para ntfy, con un notifier simulado.
- **F9 — Alcance del lock.** El lock vale por store, es decir, por perfil. Los `allowlist.repos` de `work` (`~/code/*`) y de `personal` (`~/Projects/*`) son disjuntos, así que en la práctica cubre todo. Si se solaparan, `Guard` lo rechaza al cargar el proyecto ("repo en dos perfiles"). Queda como no-objetivo.
- **F10 — `Debug` de `UiCommand`.** `SubmitRequest` sigue sin mostrar `text`; `ticket` y `repos` sí se pueden ver.
