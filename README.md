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
