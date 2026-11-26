# Spec 0003 — Uso diario desde la TUI (addendum chico a 0002)

- **Estado:** D8 aprobada por Nico (t274u); implementada directo (pedido de Nico t272u, 26/11: "no puedo crear proyectos… quiero escribir qué quiero hacer en cada proyecto"). Cambio de usabilidad, sin tocar la seguridad de 0002.
- **Motivo (diagnóstico 26/11):** `Ctrl-a c` mostraba "Crear proyectos desde la TUI no disponible en Fase 1"; el perfil `work` no tenía proyectos; la TUI solo observa el event log y no hay forma de pedirle algo a un proyecto; `maestro` sin `--profile` falla; la aprobación de hello-e2e mostraba "permiso: command (Bash)" sin decir qué comando.

## 1. Alcance

### 1.1 Crear proyectos
- `Ctrl-a c` abre el modal NUEVO PROYECTO con dos campos: **id** y **ruta del repo**. `Tab` cambia de campo, `Enter` crea, `Esc` cancela.
- Validación (mismo código que la CLI, `project_cmd::create_project`): id válido (`ProjectId`), ruta existente y raíz de un repo git (se expande `~`), id no duplicado. El error se muestra en el modal y no se cierra.
- Persistencia: `~/.config/maestro/<perfil>/projects/<id>.yaml` (formato de 0001 §7b; los proyectos viven en config, no en la DB). Al crear, se abre su pestaña y queda enfocada.
- CLI: `maestro --profile <p> project add <id> <ruta>` (alias posicional de `project new <id> --repo <ruta>`).

### 1.2 Pedirle algo a un proyecto
- En la pestaña de un proyecto, `i` (o `Enter` si no hay aprobación seleccionada) enfoca una línea de entrada **PEDIDO**; `Enter` envía, `Esc` cancela. Mientras la entrada tiene foco, las teclas no disparan acciones (incluido `q`).
- Enviar: la TUI escribe el texto en `<state_root>/requests/<ts>-<proyecto>.md` (dir `0700`, archivo `0600`) y lanza en segundo plano `current_exe() --profile <p> run ask --project <id> --request-file <archivo>` con `Command` (sin shell, sin `-c`, sin tmux), stdin nulo, stdout/stderr a `<state_root>/logs/<job-o-ts>.log`, en su propio grupo de procesos (`process_group(0)`). El job sigue si se cierra la TUI. La TUI muestra "job lanzado" y lo ve en vivo por el polling de 100 ms.
- `maestro run --request-file <archivo>`: carga el contenido como input `request` **sin** escribirlo en el event log ni en argv (solo se guarda el sha256 corto).
- Workflow incluido `workflows/{work,personal}/ask.yaml`:
  1. `plan` — `role: spec` (Claude opus): spec/plan corto (≤ 60 líneas) del pedido → `plan.md`.
  2. `approve-plan` — aprobación en la TUI mostrando `plan.md`, notify ntfy.
  3. `implement` — `role: implement` (agy neon-xhigh) con `plan.md` + pedido → `handoff.md`.
  4. `checks` — `run:` del campo opcional `check` del proyecto (p. ej. `cargo test`), pasado como input `check`; se saltea si está vacío (`when`). Respeta la allowlist.
  5. `review` — `role: review` (Claude opus) sobre el diff → `review.md`.
  - ntfy al terminar (`done`) y al bloquearse, como en 0002.
- Salida visible: el panel del proyecto muestra la actividad de cada paso (como hoy) y, al terminar un paso, la vista previa del artefacto (`plan.md`, `handoff.md`, `review.md`).

### 1.3 Aprobaciones que dicen qué se aprueba
- Claude: el resumen de la aprobación lista las reglas exactas derivadas (`Bash(cargo test --workspace)`, `Write(src/x.rs)`).
- agy: se toma el comando exacto de `tool_info.parameters.CommandLine` del paso `run_command` denegado; el resumen dice `comando: <cmd>` (≤ 200 chars, en la tabla `approvals`, nunca en `events`).
- agy no puede ejecutar comandos en headless. Si agy terminó `SUCCESS` y lo único denegado fueron `command`, el paso **no** se bloquea: se emite `Warning` "agy pidió correr: <n> comando(s), no se ejecutaron (los checks los corre maestro)" y el workflow sigue. Nada se ejecuta por esa denegación.

### 1.4 Nunca quedar trabado
- `?` abre/cierra una ayuda con todas las teclas; la barra inferior siempre muestra `?:ayuda`.
- `maestro` sin `--profile` usa `MAESTRO_PROFILE` si está; si no, error claro: "falta --profile work|personal (o MAESTRO_PROFILE)".

## 2. No-objetivos
Chat multi-turno, editar el plan dentro de la TUI, correr comandos pedidos por agy, cambiar el router, fallback de agy sin cupo.

## 3. Criterios de aceptación (SÍ/NO)
1. ¿`Ctrl-a c` con id y ruta válidos crea el YAML del proyecto y abre su pestaña?
2. ¿Una ruta inexistente, no-git o un id duplicado muestran error sin crear nada?
3. ¿`maestro --profile p project add <id> <ruta>` funciona?
4. ¿`i` en un proyecto enfoca PEDIDO, `Esc` cancela sin lanzar nada y `q` escrito ahí no sale?
5. ¿`Enter` lanza `run ask` en segundo plano, sin shell ni tmux, en su propio grupo de procesos, y la TUI lo muestra en vivo?
6. ¿El texto del pedido no aparece en argv ni en el event log?
7. ¿`ask.yaml` valida en ambos perfiles y sigue plan → aprobación → implement → checks (si hay) → review?
8. ¿La aprobación de un comando muestra el comando exacto?
9. ¿Un `SUCCESS` de agy con solo denegaciones `command` sigue el workflow con un `Warning` y sin ejecutar nada?
10. ¿`?` muestra la ayuda y la barra dice `?:ayuda`?
11. ¿`maestro` sin `--profile` usa `MAESTRO_PROFILE` o da el error claro?
12. ¿Siguen verdes todos los tests de Fase 1/2, clippy y fmt?

## 4. Enmiendas tras la revisión de Claude opus (26/11, antes de implementar del todo)

- **D8 (excepción a D3 y a la tabla §6 / criterio 10 de 0002), **aprobada por Nico (t274u, 26/11)**:** (a) los jobs lanzados desde la TUI corren en segundo plano; si el runner muere, la recuperación por heartbeat los deja `blocked` como en 0002. (b) Denegaciones de agy: si agy terminó `SUCCESS`, **todas** las denegaciones son `command` **y** el workflow tiene después un paso `checks` con `check` no vacío, el paso sigue con `Warning`; en cualquier otro caso (sin `check`, denegación mixta con `Write`/otros, agy no-`SUCCESS`) rige 0002: `waiting_approval` → reintento único → `blocked`.
- **`check` es argv, no string:** campo opcional `check: ["cargo", "test"]` en el YAML del proyecto, validado contra la allowlist del perfil al cargar el proyecto (primer token permitido, mismas reglas que `run:`). El modal de §1.1 tiene un tercer campo opcional **check** (se parte por espacios, sin comillas ni shell). El paso `checks` de `ask.yaml` ejecuta ese argv tal cual (sin re-partir, sin sustitución en el primer token).
- **Spawn:** `setsid()` en `pre_exec` (nueva sesión, sin tty), stdin nulo, y un hilo que hace `wait()` del hijo (sin zombies).
- **`--request-file`:** solo se acepta un archivo dentro de `<state_root>/requests/`, del usuario, modo `0600`, ≤ 128 KiB; la TUI lo crea con `O_EXCL` (`create_new`) y nombre `<ts>-<proyecto>-<rand>.md`; se borra cuando el job termina (`done`/`blocked`/`cancelled`).
- **Logs:** `<state_root>/logs/` en `0700`, archivos `0600`.
- **Un solo `ask` vivo por proyecto:** la TUI rechaza un segundo envío con "ya hay un pedido corriendo en <proyecto>".
- **Diff para review:** paso `diff` (`run: git diff HEAD` → `diff.patch`, tope 128 KiB de 0002 §5.6) antes de `review`, que lo usa como contexto.
- **Criterio 6 acotado:** el pedido no aparece en el argv de `maestro` ni en el event log. El prompt de agy viaja por argv (riesgo R2 de 0002, ya aceptado).

### Criterios adicionales (SÍ/NO)
13. ¿Con agy `SUCCESS` + solo `command` denegados pero **sin** `check`, el paso va a `waiting_approval` como en 0002?
14. ¿Una denegación mixta (`command` + `Write`) o agy no-`SUCCESS` sigue el camino de 0002?
15. ¿`check` se guarda como lista, se valida contra la allowlist y se ejecuta sin re-partir?
16. ¿`--request-file` fuera de `<state_root>/requests/`, con modo distinto de `0600` o > 128 KiB se rechaza con exit 2?
17. ¿Los logs y requests quedan `0700`/`0600`, el request se borra al terminar el job y la TUI no deja zombies?
18. ¿Un segundo pedido al mismo proyecto con un `ask` vivo se rechaza?
19. ¿`MAESTRO_PROFILE` inválido da error claro (exit 2)?
20. ¿El YAML creado por `project add`/modal queda `0600` y una ruta que es symlink a un directorio sensible (`~/.ssh`, `/etc`) se rechaza?
