# maestro 🎼

Orquestá tus agentes de código (Claude Code, agy y Grok Build opcional) desde una sola terminal,
con workflows YAML que gastan pocos tokens.

![Demo de la TUI de maestro (modo `--demo`)](docs/demo/maestro-demo.gif)

*Grabación de la TUI en modo `--demo`: datos de ejemplo, sin agentes reales. El tape para reproducirla está en `docs/demo/maestro-demo.tape`.*

## Qué hace
- Corre los CLI en modo headless y muestra su progreso, tokens y aprobaciones en una TUI.
- Ejecuta "partituras" (workflows YAML): los pasos deterministas son scripts y solo los pasos de juicio usan un LLM.
- Rutea por rol: specs y review → Claude (modelo top configurable), implementación → agy Neon, fan-out paralelo → varios agy Hydrogen en worktrees separados. Grok Build es opcional/fallback.
- Perfiles `work` y `personal` totalmente separados.

## Qué NO hace
- No usa API keys pagas ni saltea permisos de los CLI.
- No hace merge, deploy ni cambios en Jira sin tu aprobación explícita.

## Uso
    maestro --profile work                                 # TUI
    maestro --profile work run ticket-to-pr ticket=PROJ-52 # correr workflow
    maestro --profile work jobs                            # listar jobs y aprobaciones
    maestro --profile work retry <job-id>                  # reintentar job bloqueado (tecla R en la TUI)

## Cómo usarlo hoy

### Instalación local

```bash
cargo install --path crates/maestro-cli --locked
ln -sf ~/.cargo/bin/maestro ~/.local/bin/maestro
```

### Comandos reales (perfil obligatorio: `--profile` o `MAESTRO_PROFILE`)

Podés pasar `--profile work|personal` en cada comando o definir `MAESTRO_PROFILE=personal` (o `work`) en tu entorno. Si faltan ambos, `maestro` falla con `falta --profile work|personal (o MAESTRO_PROFILE)`.

```bash
# Definir perfil por entorno (opcional; --profile siempre tiene prioridad)
export MAESTRO_PROFILE=personal

# Validar un workflow YAML antes de correrlo
maestro --profile personal validate workflows/personal/ask.yaml

# Probar ntfy (crea ~/.config/maestro/personal/notify.toml en 0600 y muestra la URL de suscripción)
maestro --profile personal notify test

# Registrar un proyecto (alias posicional `project add <id> <ruta>`, valida que exista y sea raíz git)
maestro --profile personal project add scratch ~/Projects/maestro-scratch
# (o la forma explícita: maestro --profile personal project new scratch --repo ~/Projects/maestro-scratch)

# Pedirle algo a un proyecto con el workflow `ask` (el archivo debe vivir en <state_root>/requests/ en 0600, <= 128 KiB; se borra al terminar el job)
maestro --profile personal run ask --project scratch --request-file ~/.local/state/maestro/personal/requests/pedido.md

# Correr hello-e2e en primer plano
maestro --profile personal run hello-e2e --project scratch

# Ver jobs recientes y aprobaciones pendientes, aprobar, rechazar o cancelar
maestro --profile personal jobs --project scratch
maestro --profile personal approve <approval-id>
maestro --profile personal reject <approval-id>
maestro --profile personal cancel <job-id>

# Abrir la TUI en vivo (o con --demo para datos ficticios)
maestro --profile personal --project scratch
```

Atajos clave en la TUI:
- `Ctrl-a c`: abre el diálogo **NUEVO PROYECTO** (`id` y ruta del repo git; `Tab` cambia de campo, `Enter` crea, `Esc` cancela).
- `i` (o `Enter` si no hay aprobación seleccionada): enfoca la línea **PEDIDO** del proyecto activo; `Enter` lanza `ask` en segundo plano y `Esc` cancela.
- `?`: abre/cierra la ayuda con todos los atajos de teclado.
- `q` pide confirmación para salir (`¿Salir de maestro? [s/N]`).
- `Ctrl-a q` sale directo y guarda `session.json`.
- `↑`/`↓` mueven entre aprobaciones; `a` aprueba, `r` rechaza y `c` cancela el job (todos con confirmación `y`/`n`).
- `R`: reintenta el job bloqueado del proyecto activo (equivalente a `maestro retry <job-id>`).

Ver el paso a paso completo de prueba manual en [docs/e2e-manual.md](docs/e2e-manual.md).

## Requisitos
Linux, Claude Code y agy autenticados con suscripción (Grok Build opcional), `gh`, ntfy opcional.

## Estado
Pre-alfa. Ver docs/architecture.md y docs/decisions/.

---

## Fase 1: compilación, pruebas y uso

La Fase 1 entrega el esqueleto completo del workspace Rust (`maestro-core`, `maestro-store`, `maestro-engine`, `maestro-router`, `maestro-adapters`, `maestro-supervisor`, `maestro-tui` y `maestro-cli`), con validación de workflows, aislamiento de perfiles, SQLite append-only, adapters/supervisor probados contra fixtures grabados y la TUI con tabs y keymap `Ctrl-a`.

### Compilación y verificación (sin red ni CLIs externos)

Requiere Rust estable (edición 2021):

```bash
cargo build --workspace
cargo test --workspace
cargo clippy --workspace -- -D warnings
cargo fmt --check
```

Ningún test requiere acceso a red ni tener `claude`, `agy` o `tmux` instalados.

### Comandos disponibles en Fase 1

```bash
# Abrir la TUI en modo demo (datos falsos deterministas, sin lanzar procesos externos)
cargo run -p maestro-cli -- --profile personal --demo
cargo run -p maestro-cli -- --profile work --demo

# Validar workflows YAML contra JSON Schema Draft 2020-12 y allowlist del perfil
# Exit 0 = válido, Exit 2 = inválido (issues con JSON Pointer por stderr; --json para salida estructurada)
cargo run -p maestro-cli -- --profile personal validate workflows/personal/side-project-feature.yaml
cargo run -p maestro-cli -- --profile work validate workflows/work/ticket-to-pr.yaml --json

# Gestionar proyectos del perfil activo (~/.config/maestro/<perfil>/projects/<id>.yaml)
cargo run -p maestro-cli -- --profile personal project list
cargo run -p maestro-cli -- --profile personal project new demo --repo ~/Projects/demo --name "Demo"
```

### Atajos de la TUI (`Ctrl-a`, nunca consume `Ctrl-b`)

- `Ctrl-a 1..9`: ir a la tab del proyecto N
- `Ctrl-a n` / `Ctrl-a p`: tab siguiente / anterior
- `Ctrl-a Tab`: volver a la tab anterior
- `Ctrl-a w`: abrir selector difuso de proyectos
- `Ctrl-a c`: diálogo para crear proyecto
- `Ctrl-a ,`: renombrar tab actual
- `Ctrl-a x`: cerrar tab (pide confirmación si hay jobs vivos)
- `Ctrl-a z`: alternar zoom del panel de log
- `Ctrl-a a`: enviar `Ctrl-a` literal
- `Ctrl-a q`: salir directamente y guardar `session.json`
- `q`: pedir confirmación (`¿Salir de maestro? [s/N]`; `s`/`y` confirma, otra tecla cancela)

### Configuración y estado por perfil (XDG)

Los valores por defecto de `profiles/{work,personal}/` se embeben en el binario (y los assets del repo se resuelven desde el *maestro home*: `--repo <PATH>` → `MAESTRO_HOME` → directorio actual/ancestros con `profiles/` y `schemas/workflow.schema.json` → ruta del repo al compilar) y se combinan por deep-merge con overlays opcionales en:

- Config: `$XDG_CONFIG_HOME/maestro/<perfil>/` (fallback `~/.config/maestro/<perfil>/`) — `profile.toml`, `allowlist.toml`, `theme.toml`, `router.yaml`, `mcp.json`, `projects/*.yaml`, `workflows/`.
- Estado: `$XDG_STATE_HOME/maestro/<perfil>/` (fallback `~/.local/state/maestro/<perfil>/`) — `maestro.sqlite`, `session.json`, `mcp/`.
- Ejemplos de referencia en el repo: `projects/examples/{maestro,work-example}.yaml` y `workflows/{personal,work}/`.

Ver [docs/architecture.md](docs/architecture.md), [docs/workflows.md](docs/workflows.md), [docs/adapters.md](docs/adapters.md) y [docs/decisions/0001-fase-0.md](docs/decisions/0001-fase-0.md).
