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
