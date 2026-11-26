# Procedimiento E2E manual (Fase 2, fuera de CI)

Este procedimiento verifica el flujo completo de `maestro` contra CLIs reales (`claude` y `agy`) y notificaciones reales por `ntfy`. **Se ejecuta únicamente a mano y fuera de CI** (la suite automatizada en CI corre sin red y sin `claude`, `agy` ni `tmux`).

## Requisitos previos

- `maestro` compilado e instalado en tu `PATH` (por ejemplo vía `cargo install --path crates/maestro-cli --locked` y `ln -sf ~/.cargo/bin/maestro ~/.local/bin/maestro`).
- `claude` y `agy` autenticados con suscripción activa.
- `git` disponible en el `PATH`.

## Pasos

1. **Crear un repositorio scratch limpio:**

   ```bash
   mkdir -p ~/Projects/maestro-scratch && cd ~/Projects/maestro-scratch
   git init && git commit --allow-empty -m init
   ```

2. **Registrar el proyecto en el perfil `personal`:**

   ```bash
   maestro --profile personal project new scratch --repo ~/Projects/maestro-scratch
   ```

3. **Probar `ntfy` y suscribirse en el teléfono:**

   ```bash
   maestro --profile personal notify test
   ```

   - En el primer uso se crea `~/.config/maestro/personal/notify.toml` (permisos `0600`) con un tópico aleatorio de 128 bits.
   - Suscribite en la app de `ntfy` del celular a la URL impresa en `stdout` y confirmá que llega el mensaje `maestro personal: prueba ok`. Nunca commitees ni compartas el tópico.

4. **Abrir la TUI en vivo en otra terminal:**

   ```bash
   maestro --profile personal --project scratch
   ```

5. **Ejecutar el workflow `hello-e2e` en primer plano:**

   ```bash
   maestro --profile personal run hello-e2e --project scratch
   ```

   `workflows/personal/hello-e2e.yaml` corre en orden:
   - `status` (`run: git status --short --branch` → `status.txt`)
   - `summarize` (`role: summarize` con Claude `haiku` → `summary.md`)
   - `approve-implement` (`approval:` con notificación `ntfy`)
   - `implement` (`role: implement` con `agy` `gemini-4-neon-xhigh` → crea `hello.txt` y `handoff.md`)
   - `verify` (`run: test -f hello.txt`, con `on_fail: { retry_with: implement, max: 1 }`)

6. **Aprobar el paso pendiente:**

   Cuando llegue el aviso `aprobación pendiente` por `ntfy` (o aparezca en el panel de aprobaciones de la TUI):
   - **Desde la TUI:** seleccioná la aprobación con `↑`/`↓`, apretá `a` y confirmá con `y`.
   - **Desde otra terminal (CLI):** consultá el ID con `maestro --profile personal jobs --project scratch` y aprobá con:

     ```bash
     maestro --profile personal approve <approval-id>
     ```

7. **Verificar el resultado:**

   - `maestro run` termina con código de salida `0` y existe `~/Projects/maestro-scratch/hello.txt` con el texto `hola maestro`.
   - `maestro --profile personal jobs --project scratch` muestra el job en estado `done`.
   - En la TUI se ven los pasos completados, los tokens por paso/job y el cupo observado de Claude (`5 h` / `7 d`).

8. **Variante de cancelación:**

   Repetí el paso 5 (`maestro --profile personal run hello-e2e --project scratch`), aprobá `approve-implement` y, mientras corre `implement`, apretá `c` (y confirmá con `y`) en la TUI —o ejecutá `maestro --profile personal cancel <job-id>` / `Ctrl-C` en la terminal del runner—. Verificá:
   - El job termina en estado `cancelled` (exit code `4` en `maestro run`).
   - `pgrep -f "agy -p"` no devuelve procesos lanzados por Maestro.
   - `tmux ls` queda exactamente igual que antes (Maestro nunca toca `tmux`).

## Costo esperado

Valores orientativos a confirmar contra el `usage` real registrado en el event log:

- `summarize` con `claude` (`haiku`): ~36–40 k tokens (casi todo caché).
- `implement` con `agy` (`gemini-4-neon-xhigh`): ~15–25 k tokens.
- **Total de `hello-e2e`:** ~55–65 k tokens (menos del 1 % de la ventana de 5 h).
- Variante con `spec` (`opus`): ~36 k tokens (~0,27 USD de equivalente de lista informativo; solo suscripción).

> **Nota sobre fallback:** no se fuerza un agotamiento real de cupo durante el e2e manual. El fallback `claude -> agy` (`gemini-4-neon-xhigh`) ante `QUOTA_EXHAUSTED` queda cubierto por fixtures en los tests automatizados.
