# 0003b — Hotfix de presupuesto del workflow `ask` (27/11)

- **Incidente (t282ua0):** perfil work, proyecto app-link, job `j20261127-121014-e25d`. Quedó `blocked` en `plan` (Claude opus) con `BUDGET_EXCEEDED` y `tokens=568157`.
- **Causa (verificada en el event log):**
  - Tokens contables según D4 (`total - cache_read`, `maestro-core/src/budget.rs`): 568157 - 509744 = **58413**, por debajo del tope de 60000. **El cache no se contaba**: D4 se cumple.
  - Lo que cortó fue el **tope de turnos**: `turns: 10`, que se pasa como `--max-turns 10`. En un repo real opus necesitó más de 10 turnos (Read/Grep/Glob).
- **Fix inmediato (este commit):**
  - `plan`: `{ tokens: 300000, turns: 40, minutes: 15 }`.
  - `review`: `{ tokens: 200000, turns: 30, minutes: 10 }`.
  - En los dos perfiles.
- **Pendiente** (cupo de agy agotado hasta ≈11:56 ART; corre un launcher):
  - el motivo del bloqueo en la TUI, en ntfy y en `jobs` (`bloqueado: presupuesto excedido (turnos N > M)`);
  - `maestro retry <job>` y la tecla `R`;
  - conservar el request de los jobs bloqueados.

## Criterios (SÍ/NO)
1. ¿`ask.yaml` valida en work y personal con los topes nuevos?
2. ¿`countable_tokens` sigue excluyendo `cache_read`?
3. ¿Un plan de opus en app-link termina sin `BUDGET_EXCEEDED` por turnos?

## Parte 2

- **Regresión D4 (`maestro-core`):** test con los números reales del incidente (`total=568157`, `cache_read=509744` → `countable_tokens=58413 < 60000`, mientras `11 > 10` dispara turnos).
- **Motivo de bloqueo en todas las superficies:**
  - `Event::StepFinished.detail: Option<String>` (`serde(default, skip_serializing_if = "Option::is_none")`), poblado desde `ExecutionResult.error_detail` en fallas y sanitizado (una línea, sin caracteres de control, máx. 200 caracteres).
  - `block_reason_es(code, detail)` en `maestro-core`: traduce a español usando solo `ErrorCode` y cotas numéricas parseadas de presupuesto/timeout (nunca texto libre del agente), p. ej. `presupuesto excedido (turnos 11 > 10)`, `presupuesto excedido (tokens 61234 > 60000)`, `tiempo agotado`, `permiso denegado`, `sin cupo del agente`.
  - `NotifyEvent.reason: Option<String>` (`serde(default)`), renderizado en ntfy como `job <id> bloqueado en <step>: <reason>` (fallback al código), sin texto libre.
  - TUI (`maestro-tui`): `StepFinished` fallido agrega `bloqueado: <reason>` al panel `LOG` y muestra `blocked · <reason>` junto al estado del job en `WORKFLOW`.
  - CLI `maestro jobs`: agrega el mismo motivo en español para jobs `blocked` a partir del último `StepFinished` fallido en el store.
- **Reintento (`maestro retry <job>` y tecla `R`):**
  - El archivo `--request-file` (`0600`) se conserva si el job queda `blocked` y se borra en `done`/`cancelled`; su referencia privada se guarda en `<state_root>/requests/<job>.ref` (`0600`, nunca en `events`).
  - `maestro --profile <p> retry <job>` relanza el mismo workflow + proyecto con el mismo pedido (nuevo job ID, en primer plano, con los mismos guardas de request file y la regla de un solo `ask` vivo por proyecto). Sale con código `2` si el job no está bloqueado o si falta el pedido original (`el pedido original ya no está; volvé a escribirlo con i en la TUI`).
  - En la TUI, `R` sobre un job bloqueado emite `UiCommand::RetryJob { job }`, atendido en `tui_runner.rs` lanzando `current_exe --profile <p> [--repo <home>] retry <job>` en segundo plano (`setsid`, stdin nulo, logs `0600`, hilo reaper); `?` lista `R`.

### Criterios Parte 2 (SÍ/NO)
1. ¿Los eventos `StepFinished` anteriores sin `detail` siguen deserializando sin error?
2. ¿TUI (`LOG` y `WORKFLOW`), `maestro jobs` y ntfy muestran el motivo del bloqueo en español sin filtrar texto libre del agente ni el texto del pedido?
3. ¿Los jobs `blocked` conservan su request file (`0600`) y `.ref`, permiten relanzarse con `maestro retry <job>` o `R`, y los borran al terminar `done`/`cancelled`?
4. ¿`maestro retry <job>` sale con código `2` si el job no está bloqueado o si el pedido ya no está (`el pedido original ya no está; volvé a escribirlo con i en la TUI`)?
