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
