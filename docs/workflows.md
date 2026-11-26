# Workflows de Maestro

Los workflows son archivos YAML declarativos validados contra `schemas/workflow.schema.json` (JSON Schema Draft 2020-12) y contra las reglas semánticas de `maestro-engine` **antes** de ejecutar cualquier paso.

## Estructura general

```yaml
name: side-project-feature
profile: personal          # "work" | "personal"
inputs:
  feature: { type: string, required: true }
defaults:
  budget: { turns: 20, minutes: 20 }
acceptance:
  - "¿La funcionalidad compila y pasa cargo test?"
steps:
  - id: status
    run: git status --short
    out: status.txt
```

## Tipos de paso (`oneOf`)

Cada paso debe tener un `id` (`^[a-z][a-z0-9-]{0,62}$`) y exactamente uno de:

1. `run`: comando de shell cuya primera palabra debe estar en `allowlist.binaries` del perfil (no se permite `${...}` en el primer token ni `tmux`). Admite `idempotency`.
2. `role`: paso LLM (`spec`, `review`, `implement`, `fanout-worker`, `summarize`, `classify`, `commit-msg`). Admite `skill`, `output_schema`, `out`, `mcp` (validados contra `allowlist.mcp`).
3. `approval`: compuerta humana `{ show: string | [string], action?: string, notify?: ntfy | none }`.
4. `fanout` + `step`: abanico paralelo (`max: 1..=3`, `require_disjoint_files: bool`, `worktree`, `from`) con un sub-paso `step` que define `role` (en Fase 1 solo se valida).

## Condiciones (`when`), contexto (`context`) y aceptación

- `when`: `${<step>.<campo>} (==|!=) (true|false|<int>|"<str>")`, donde `<step>` debe ser un paso declarado anteriormente.
- `context`: artefacto `out` de un paso previo, una clave de `inputs`, o un builtin (`diff`, `conflict_diff`, `contracts`, `repo:<path>`, `subtask:${i}`, `files:${...}`, `test_failures:trim(<n>)`).
- `acceptance` (top-level y por paso): cada criterio debe ser no vacío y terminar en `?` (regla SÍ/NO).

## Validación por CLI

```bash
maestro --profile personal validate workflows/personal/side-project-feature.yaml
```

Sale con código `0` si es válido o `2` si hay errores (reportados con JSON Pointer, o en JSON con `--json`).
