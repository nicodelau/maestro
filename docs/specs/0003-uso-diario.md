# Spec 0003 — Uso diario desde la TUI (addendum chico a 0002)

- **Estado:** implementada directo (pedido de Nico t272u, 26/11: "no puedo crear proyectos… quiero escribir qué quiero hacer en cada proyecto"). Cambio de usabilidad, sin tocar la seguridad de 0002.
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
