# Spec 0001 — Fase 1: esqueleto (SDD + TDD)

- Estado: **Aprobada** (Nico, t252u, 26/11)
- Fecha: 26/11/2026, Buenos Aires (UTC-3)
- Aprobaciones: Nico (t252u, 26/11): una DB por perfil con `project_id`; `mcp:` en agy = warning
- Base: `docs/propuesta.md` (§4, §6, §7, §7b, §9, §11), `docs/decisions/0001-fase-0.md` (ADR 0001) y los fixtures de `tests/fixtures/{claude,agy}/`.
- Reglas duras: solo suscripción (nada de API paga), **cero red en tests**, permisos nativos intactos, ningún secreto en el repo y **Maestro nunca toca sesiones de tmux** del usuario.

---

## 1. Objetivo

Dejar un binario `maestro` que compila, con el workspace Cargo armado, que:
1. carga un perfil (`work` | `personal`) con separación estricta,
2. parsea y valida workflows YAML **antes** de ejecutar nada,
3. persiste eventos en un SQLite append-only por perfil,
4. sabe construir comandos headless de `claude` y `agy` y normalizar su salida a un `ExecutionResult`, probado **solo** contra fixtures grabados,
5. supervisa procesos (grupos, timeouts, cancelación, semáforos agy),
6. muestra una TUI mínima en Ratatui con tabs de proyectos, keymap `Ctrl-a` y paneles alimentados por el event log (datos falsos), con sesión persistente.

## 2. Alcance y no-objetivos

**Alcance:** los puntos 1–6 de arriba, más los archivos de perfil del repo (sin secretos), el JSON Schema de workflows, dos workflows de ejemplo y `docs/adapters.md`/`docs/workflows.md`.

**No-objetivos (Fase 1):**
- Ejecutar modelos reales desde la TUI o desde los tests.
- Lógica de fallback del router más allá del contrato (`may_fallback`), ntfy, Notion, Jira, acciones de GitHub.
- Ejecución de fan-out, worktrees, merge de worktrees.
- Cliente remoto SSH, daemon separado, outbox real.
- Caché, context packer, recorte de logs, presupuestos aplicados (el `budget:` se valida pero solo `minutes` se usa, como timeout).
- Grok Build (el router lo acepta como candidato, el resolver devuelve `ADAPTER_UNSUPPORTED`).

## 3. Crates

Workspace: `members = ["crates/*"]`, `exclude = ["crates/maestro-context", "crates/maestro-tools"]`. Las dependencias externas se fijan **una sola vez** en `[workspace.dependencies]` del `Cargo.toml` raíz (T1), así ningún otro sub-task toca ese archivo.

| Crate | Fase 1 | Responsabilidad | Depende de |
|---|---|---|---|
| `maestro-core` | **real** | Tipos: `Profile`, ids, `ErrorCode`, `MaestroError`, eventos, `ExecutionResult`, tipos de config, `ProfileGuard`, `RedactedArgv`, traits `EventSink` y `SessionRegistry` | — |
| `maestro-store` | **real** | SQLite append-only: `events`, `jobs`, `agent_sessions`, `meta` | core |
| `maestro-engine` | **real** | Parser YAML, JSON Schema, validación semántica, plan (orden + guards), tabla de transiciones de estado. **Sin runner** | core |
| `maestro-router` | **contrato** | Parseo de `router.yaml`, alias → slug, candidato primario por rol, `may_fallback`. Sin scheduling ni fallback efectivo | core |
| `maestro-adapters` | **real** | Builders de comando y parsers stream-json de `claude` y `agy`; manifest de fixtures | core |
| `maestro-supervisor` | **real** | `Executor` (real y fake), grupos de procesos, timeouts, cancelación, guard pre-spawn, semáforos agy/claude, archivo MCP por paso | core, adapters |
| `maestro-tui` | **real (mínima)** | Keymap, `App`, proyección de eventos, widgets, sesión persistente, datos demo | core |
| `maestro-cli` | **real** | Args, rutas XDG, carga y overlay de config, subcomandos `validate`/`project`, arranque TUI | todos |
| `maestro-context` | **fuera** | Queda con `.gitkeep`, no es miembro (Fase 4) | — |
| `maestro-tools` | **fuera** | Queda con `.gitkeep`, no es miembro | — |

Crates externos permitidos (fijados en T1): `serde`, `serde_json`, `serde_yaml`, `toml`, `thiserror`, `jsonschema` (validación offline, esquema embebido con `include_str!`), `rusqlite` (feature `bundled`), `tokio` (`process`, `rt-multi-thread`, `time`, `sync`, `macros`, `io-util`), `tokio-util` (`CancellationToken`), `async-trait`, `nix` (`signal`, `process`), `sha2`, `ratatui`, `crossterm`, `clap` (derive), `dirs`, `tempfile` (dev), `insta` (dev). Nada que haga red en runtime.

## 4. Interfaces públicas (spec, no implementación)

### 4.1 `maestro-core`

```rust
pub enum Profile { Work, Personal }              // FromStr: solo "work" | "personal"
pub enum AgentKind { Claude, Agy, Grok }
pub struct ProjectId(String);                    // ^[a-z0-9][a-z0-9-]{0,62}$
pub struct JobId(String);  pub struct StepId(String);

#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    // de la propuesta / ADR 0001
    QuotaExhausted, AuthRequired, PolicyDenied, Network,
    AdapterUnsupported, OutputInvalid, PaidApiRequired, Unknown,
    // nuevos en Fase 1
    WorkflowInvalid, ProfileMismatch, ConfigInvalid,
    Timeout, Cancelled, BudgetExceeded, StoreError,
}
impl ErrorCode { pub fn is_fallback_eligible(self) -> bool; } // true solo para QuotaExhausted

#[derive(thiserror::Error, Debug)]
pub struct MaestroError { pub code: ErrorCode, pub message: String, pub detail: Option<serde_json::Value> }
pub type Result<T> = std::result::Result<T, MaestroError>;

pub enum Outcome { Success, Failure(ErrorCode) }
pub struct TokenUsage { pub input: u64, pub output: u64, pub cache_read: u64,
                        pub cache_creation: u64, pub thinking: u64, pub total: u64 }
pub struct QuotaSnapshot { pub status: String, pub rate_limit_type: Option<String>,
                           pub resets_at: Option<i64>, pub five_hour: Option<f64>, pub seven_day: Option<f64> }
pub struct ExitStatusInfo { pub code: Option<i32>, pub signal: Option<i32>, pub timed_out: bool, pub cancelled: bool }

pub struct ExecutionResult {
    pub agent: AgentKind,
    pub outcome: Outcome,
    pub exit: ExitStatusInfo,
    pub model_reported: Option<String>,          // init.model (claude) / init.init.model (agy)
    pub external_session_id: Option<String>,     // session_id / conversation_id
    pub permission_mode: Option<String>,
    pub response_text: Option<String>,           // NO va al event log
    pub usage: TokenUsage,
    pub quota: Option<QuotaSnapshot>,
    pub permission_denials: Vec<String>,
    pub list_price_equivalent_usd: Option<f64>,  // total_cost_usd: equivalente de lista, nunca gasto
    pub duration_ms: u64,
    pub stderr_tail: String,                     // ≤ 4 KiB
    pub error_detail: Option<String>,
}
impl ExecutionResult { pub fn is_success(&self) -> bool; }

pub enum JobStatus  { Queued, Running, WaitingApproval, Verifying, Done, Blocked, Cancelled }
pub type StepStatus = JobStatus;

pub struct RedactedArgv(Vec<String>);            // el prompt se reemplaza por "<prompt sha256:…>"
impl RedactedArgv { pub fn new(argv: &[String], prompt_index: Option<usize>, stdin_prompt: Option<&str>) -> Self; }

#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    JobCreated { workflow: String },
    JobStatusChanged { from: JobStatus, to: JobStatus },
    StepStatusChanged { from: StepStatus, to: StepStatus },
    ProcessSpawned { agent: AgentKind, pid: u32, pgid: i32, argv: RedactedArgv },
    ProcessExited { pid: u32, exit: ExitStatusInfo },
    AgentInit { agent: AgentKind, model: String, external_session_id: String, permission_mode: Option<String> },
    LogLine { agent: Option<AgentKind>, text: String },          // truncado a 200 chars
    TokenUsage { agent: AgentKind, usage: TokenUsage },
    QuotaObserved { agent: AgentKind, quota: QuotaSnapshot },
    ApprovalRequested { id: String, summary: String },
    ApprovalResolved { id: String, approved: bool },
    StepFinished { outcome: Outcome, exit_code: Option<i32> },
    Warning { code: ErrorCode, message: String },
}
pub struct EventEnvelope { pub seq: Option<i64>, pub ts_ms: i64, pub profile: Profile,
                           pub project: ProjectId, pub job: Option<JobId>, pub step: Option<StepId>, pub event: Event }

pub trait EventSink: Send + Sync { fn append(&self, e: EventEnvelope) -> Result<i64>; }
pub trait SessionRegistry: Send + Sync {
    fn is_recorded(&self, agent: AgentKind, external_id: &str) -> Result<bool>;
    fn record(&self, agent: AgentKind, external_id: &str, project: &ProjectId,
              job: &JobId, step: &StepId, model: &str) -> Result<()>;
}

// config (solo tipos + validación de invariantes; la carga de archivos vive en maestro-cli)
pub struct ProfileConfig { pub name: Profile, pub accent: String, pub agy: AgyLimits, pub claude: ClaudeLimits,
                           pub ntfy_topic_prefix: String }
pub struct AgyLimits { pub max_procs: u8 /* 1..=3 */, pub max_agy_per_project: u8 /* 1..=max_procs, default 2 */,
                       pub print_timeout_grace_secs: u32 }
pub struct ClaudeLimits { pub max_procs: u8 /* default 1 */ }
pub struct Allowlist { pub profile: Profile, pub binaries: Vec<String>, pub mcp: Vec<String>,
                       pub repos: Vec<String> /* globs con ~ */, pub workflow_dirs: Vec<String> }
pub struct Theme { pub accent: String, pub frame: String, pub muted: String, pub ok: String, pub warn: String,
                   pub err: String, pub icons: ThemeIcons }
pub struct ProjectConfig { pub id: ProjectId, pub name: String, pub profile: Profile, pub repo: String,
                           pub default_branch: String, pub workflows: Vec<String>, pub router: Option<serde_yaml::Value>,
                           pub mcp: Vec<String>, pub budget: Option<ProjectBudget>, pub layout: String, /* + memory, notify */ }

pub struct ProfileGuard { /* profile + allowlist */ }
impl ProfileGuard {
    pub fn new(profile: Profile, allowlist: Allowlist) -> Result<Self>;          // PROFILE_MISMATCH si allowlist.profile ≠ profile
    pub fn profile(&self) -> Profile;
    pub fn check_project(&self, p: &ProjectConfig) -> Result<()>;                // profile, repo glob, mcp
    pub fn check_workflow(&self, declared: Profile, path: &Path) -> Result<()>;  // profile y path dentro de workflow_dirs
    pub fn check_binary(&self, program: &str) -> Result<()>;                     // basename ∈ binaries; "tmux" siempre denegado
    pub fn check_mcp(&self, name: &str) -> Result<()>;
}
```

### 4.2 `maestro-store`

```rust
pub struct Store { /* Mutex<rusqlite::Connection>, profile */ }
impl Store {
    pub fn open(path: &Path, profile: Profile) -> Result<Self>;    // crea schema v1; PROFILE_MISMATCH si meta.profile difiere
    pub fn open_in_memory(profile: Profile) -> Result<Self>;
    pub fn create_job(&self, project: &ProjectId, job: &JobId, workflow: &str) -> Result<()>;
    pub fn job(&self, job: &JobId) -> Result<Option<JobRow>>;
    pub fn events_for_project(&self, project: &ProjectId, after_seq: i64, limit: usize) -> Result<Vec<EventEnvelope>>;
}
impl EventSink for Store {}        // append + proyección de jobs en la MISMA transacción
impl SessionRegistry for Store {}
pub struct JobRow { pub job: JobId, pub project: ProjectId, pub workflow: String, pub status: JobStatus,
                    pub created_ms: i64, pub updated_ms: i64 }
```

### 4.3 `maestro-engine`

```rust
pub struct ValidationContext<'a> { pub guard: &'a ProfileGuard, pub allowed_dirs: &'a [PathBuf] }
pub fn load_workflow(path: &Path, ctx: &ValidationContext) -> std::result::Result<ValidatedWorkflow, Vec<ValidationIssue>>;
pub fn parse_and_validate(yaml: &str, origin: &Path, ctx: &ValidationContext)
    -> std::result::Result<ValidatedWorkflow, Vec<ValidationIssue>>;

pub struct ValidationIssue { pub rule: Rule, pub pointer: String /* JSON Pointer, ej. /steps/3/fanout/max */, pub message: String }
pub enum Rule { Schema, DuplicateStepId, UnknownStepRef, WhenSyntax, ContextRefUnknown, AcceptanceNotYesNo,
                ProfileMismatch, PathOutsideProfile, BinaryNotAllowed, McpNotAllowed, McpOnNonLlmStep,
                IdempotencyNotOnRun, FanoutMaxExceeded }

pub struct ValidatedWorkflow { /* privado: solo lo construye parse_and_validate */ }
impl ValidatedWorkflow { pub fn workflow(&self) -> &Workflow; pub fn plan(&self) -> Plan; }
pub struct Plan { pub steps: Vec<PlannedStep> }      // orden de declaración + guard `when` parseado
pub enum WhenExpr { Cmp { path: Vec<String>, op: CmpOp, literal: Literal } }
pub fn transition(from: StepStatus, to: StepStatus) -> Result<StepStatus>; // WORKFLOW_INVALID si no está en la tabla §6.4
```

`Workflow`/`Step` son structs serde con `deny_unknown_fields`, espejo de §5.4. El executor (Fase 2) solo acepta `&ValidatedWorkflow`: un workflow inválido no puede llegar a ejecutarse por tipo.

### 4.4 `maestro-router`

```rust
pub enum Role { Spec, Review, Implement, FanoutWorker, Summarize, Classify, CommitMsg }
pub struct Candidate { pub agent: AgentKind, pub alias: Option<String> }   // "claude@claude.top", "grok"
pub struct RouterConfig { pub models: BTreeMap<String, String>, pub roles: BTreeMap<Role, Vec<Candidate>>,
                          pub limits: RouterLimits, pub fallback_on: Vec<ErrorCode> }
impl RouterConfig {
    pub fn from_yaml(s: &str) -> Result<Self>;          // CONFIG_INVALID si fallback_on ≠ [QUOTA_EXHAUSTED]
                                                        // o si agy_forbidden_flags no incluye -c, --continue, --dangerously-skip-permissions
    pub fn resolve_model(&self, alias: &str) -> Result<&str>;           // ADAPTER_UNSUPPORTED si no existe
    pub fn primary(&self, role: Role) -> Result<ResolvedTarget>;        // Grok → ADAPTER_UNSUPPORTED en Fase 1
}
pub struct ResolvedTarget { pub agent: AgentKind, pub alias: String, pub slug: String }
pub fn may_fallback(code: ErrorCode) -> bool;          // == code.is_fallback_eligible()
```

### 4.5 `maestro-adapters`

```rust
pub struct Invocation<'a> {
    pub prompt: &'a str, pub model_slug: &'a str, pub max_turns: Option<u32>,
    pub timeout: Duration, pub resume: Option<&'a str>, pub mcp_config: Option<&'a Path>,
    pub allowed_tools: &'a [String], pub permission_mode: Option<&'a str>, pub cwd: &'a Path,
}
pub struct CommandSpec { pub program: String, pub args: Vec<String>, pub stdin: Option<String>,
                         pub cwd: PathBuf, pub prompt_arg_index: Option<usize>, pub hard_timeout: Duration }
pub trait Adapter: Send + Sync {
    fn kind(&self) -> AgentKind;
    fn build_command(&self, inv: &Invocation, sessions: &dyn SessionRegistry) -> Result<CommandSpec>;
    fn new_parser(&self, requested_model: &str) -> Box<dyn StreamParser>;
}
pub trait StreamParser: Send {
    fn feed_line(&mut self, line: &str) -> Vec<AgentEvent>;   // JSON inválido marca el stream como inválido, no paniquea
    fn finish(self: Box<Self>, exit: ExitStatusInfo, stderr_tail: &str, duration_ms: u64) -> ExecutionResult;
}
pub enum AgentEvent { Init { model: String, external_session_id: String, permission_mode: Option<String>, api_key_source: Option<String> },
                      TextDelta(String), Usage(TokenUsage), Quota(QuotaSnapshot), Finished }
pub struct ClaudeAdapter; pub struct AgyAdapter;
pub fn assert_no_forbidden(agent: AgentKind, spec: &CommandSpec) -> Result<()>;  // POLICY_DENIED
pub mod fixtures { pub struct FixtureManifest; pub struct FixtureEntry; pub fn load_manifest(root: &Path) -> Result<FixtureManifest>; }
```

### 4.6 `maestro-supervisor`

```rust
#[async_trait] pub trait Executor: Send + Sync {
    async fn spawn(&self, spec: &CommandSpec) -> Result<Box<dyn RunningProcess>>;
}
#[async_trait] pub trait RunningProcess: Send {
    fn pid(&self) -> u32; fn pgid(&self) -> i32;
    async fn next_stdout_line(&mut self) -> Option<String>;
    async fn wait(&mut self) -> ExitStatusInfo;
    async fn terminate(&mut self, grace: Duration) -> ExitStatusInfo;  // SIGTERM al grupo, grace, SIGKILL al grupo
    fn stderr_tail(&self) -> String;
}
pub struct RealExecutor;                                 // tokio::process + process_group(0)
pub struct FakeExecutor;                                 // reproduce un fixture del manifest
impl FakeExecutor { pub fn from_manifest(root: &Path, id: &str) -> Result<Self>;
                    pub fn with_exit_code(self, code: i32) -> Self; pub fn with_line_delay(self, d: Duration) -> Self;
                    pub fn spawn_count(&self) -> usize; }
pub struct AgyPermits;
impl AgyPermits { pub fn new(max_procs: u8, max_per_project: u8) -> Result<Self>;
                  pub async fn acquire(&self, project: &ProjectId, cancel: &CancellationToken) -> Result<AgyPermit>;
                  pub fn in_use(&self) -> usize; }
pub struct StepRun { pub project: ProjectId, pub job: JobId, pub step: StepId, pub adapter: Arc<dyn Adapter>,
                     pub prompt: String, pub model_slug: String, pub resume: Option<String>,
                     pub mcp_servers: Vec<String>, pub timeout: Duration, pub cwd: PathBuf }
pub struct Supervisor { /* executor, sink, sessions, guard, agy_permits, claude_permits, mcp_catalog, state_dir, grace */ }
impl Supervisor { pub async fn run_step(&self, req: StepRun, cancel: CancellationToken) -> ExecutionResult; }
```

### 4.7 `maestro-tui`

```rust
pub enum Action { GoTo(usize), Next, Prev, Last, OpenPicker, CreateProject, Rename, Close,
                  ToggleZoom, SendLiteralCtrlA, Passthrough(KeyEvent), None }
pub struct Keymap { /* prefix: KeyEvent (default Ctrl-a), pending: bool */ }
impl Keymap { pub fn new(prefix: KeyEvent) -> Self; pub fn handle(&mut self, key: KeyEvent) -> Action; }
pub struct ProjectView { pub agents: Vec<AgentRow>, pub workflow: Option<WorkflowRow>, pub log: VecDeque<String>,
                         pub tokens: TokenPanel, pub approvals: Vec<ApprovalRow>, pub badge: TabBadge }
impl ProjectView { pub fn fold(project: &ProjectId, events: &[EventEnvelope]) -> Self; }
pub enum TabBadge { Running, Approvals(u32), Failed, Done, Idle }   // ◉ ⚑N ✖ ✔ ○
pub struct App { /* profile, theme, tabs, active, last, zoom, modal */ }
impl App { pub fn new(profile: Profile, theme: Theme, session: Session, views: Vec<(ProjectConfig, ProjectView)>) -> Self;
           pub fn apply(&mut self, a: Action); pub fn render(&self, f: &mut ratatui::Frame);
           pub fn session(&self) -> Session; }
pub struct Session { pub version: u32, pub profile: Profile, pub tabs: Vec<ProjectId>,
                     pub active: Option<ProjectId>, pub last: Option<ProjectId>, pub zoom: bool }
pub fn load_session(path: &Path, profile: Profile, known: &[ProjectId]) -> Result<(Session, Vec<String> /*warnings*/)>;
pub fn save_session(path: &Path, s: &Session) -> Result<()>;   // tmp + fsync + rename
pub mod demo { pub fn fake_events(profile: Profile, projects: &[ProjectId]) -> Vec<EventEnvelope>; }
```

### 4.8 `maestro-cli`

```
maestro --profile <work|personal> [--project <id>] [--demo]   # TUI
maestro --profile <p> validate <workflow.yaml>                # exit 0 válido, 2 inválido (issues por stderr, JSON con --json)
maestro --profile <p> project list
maestro --profile <p> project new <id> --repo <path> [--name <n>]   # escribe en ~/.config/maestro/<p>/projects/<id>.yaml
```
`ConfigPaths { config_root, state_root }` se inyecta (tests usan `tempfile`, nunca el `$HOME` real). Default: `$XDG_CONFIG_HOME/maestro/<p>/` y `$XDG_STATE_HOME/maestro/<p>/` (fallback `~/.config`, `~/.local/state`). `--profile` es obligatorio y no se cambia en caliente.

## 5. Formatos de datos

### 5.1 Perfiles: defaults en el repo + overlay local

Los archivos de `profiles/<p>/` se embeben en el binario (`include_str!`). Si existe el mismo archivo en `~/.config/maestro/<p>/`, se hace **deep merge** (mapas se mergean, listas se reemplazan). El overlay **no** puede cambiar `name`/`profile` (→ `PROFILE_MISMATCH`). La sesión `<p>` **nunca** lee `~/.config/maestro/<otro>/`.

`profiles/personal/profile.toml`:
```toml
name = "personal"
accent = "teal"
ntfy_topic_prefix = "personal-"
[agy]
max_procs = 3              # tope duro: >3 → CONFIG_INVALID
max_agy_per_project = 2
print_timeout_grace_secs = 10
[claude]
max_procs = 1
```

`profiles/personal/allowlist.toml`:
```toml
profile = "personal"
binaries = ["claude", "agy", "git", "make", "cargo", "gh", "gitleaks", "maestro-tools"]
mcp = ["context7", "mem0"]
repos = ["~/Projects/*"]
workflow_dirs = ["workflows/personal", "~/.config/maestro/personal/workflows"]
```
`work` igual, con `profile = "work"`, `accent = "amber"`, `mcp = ["context7"]`, `repos = ["~/code/*"]`, `workflow_dirs = ["workflows/work", "~/.config/maestro/work/workflows"]`. Sin nombres de org, URLs, IDs ni tokens.

`profiles/<p>/theme.toml`:
```toml
accent = "#F5A623"   # work ámbar; personal "#2EC4B6" verde agua
frame = "rounded"
muted = "#7A7A7A"
ok = "#5FD787"
warn = "#F5A623"
err = "#FF5F5F"
[icons]
running = "◉"
approval = "⚑"
failed = "✖"
done = "✔"
idle = "○"
```

`profiles/<p>/router.yaml`: el de propuesta §6, con `fallback_on: [QUOTA_EXHAUSTED]` y `limits.agy_forbidden_flags` obligatorios.

MCP: el catálogo real de servidores (`mcp.json`, formato Claude) vive **solo** en `~/.config/maestro/<p>/mcp.json`. El supervisor escribe por paso `<state>/mcp/<job>-<step>.json` con el subconjunto declarado en `mcp:` (o `{"mcpServers":{}}` si está vacío), permisos `0600`.

### 5.2 Proyectos

`projects/examples/maestro.yaml` (ya existe) define el formato. Los reales: `~/.config/maestro/<p>/projects/*.yaml`. Un proyecto con `profile` distinto al de la sesión, repo fuera de `allowlist.repos` o MCP fuera de `allowlist.mcp` **no carga** (error tipado, la TUI muestra un `Warning`).

### 5.3 Estado y sesión

`~/.local/state/maestro/<p>/`: `maestro.sqlite`, `session.json`, `mcp/`.

`session.json`:
```json
{ "version": 1, "profile": "personal", "tabs": ["maestro", "blog"], "active": "maestro", "last": "blog", "zoom": false }
```
Faltante → default. Corrupto → se renombra a `session.json.corrupt-<ts_ms>` y default + warning. `profile` distinto → `PROFILE_MISMATCH` (no se abre). Tabs de proyectos que no cargaron → se descartan con warning.

### 5.4 Workflow YAML (JSON Schema: `schemas/workflow.schema.json`, draft 2020-12)

Top-level: `name` (req), `profile` (req, `work|personal`), `inputs`, `defaults.budget`, `acceptance` (lista de strings), `steps` (req, ≥1). `additionalProperties: false` en todos los niveles.

Cada step: `id` (req, `^[a-z][a-z0-9-]{0,62}$`) y **exactamente uno** de `run` | `role` | `approval` | `fanout` (`oneOf`). Campos:

| Campo | Tipo | Reglas |
|---|---|---|
| `run` | string | Primer token ∈ `allowlist.binaries` (`${…}` no permitido en el primer token) |
| `role` | enum `spec,review,implement,fanout-worker,summarize,classify,commit-msg` | `skill`, `output_schema`, `out` opcionales |
| `approval` | `{show: string\|[string], action?: string, notify?: ntfy\|none}` | |
| `fanout` | `{from, max: 1..=3, require_disjoint_files: bool, worktree}` + `step:` anidado con `role` | Solo se valida, no se ejecuta |
| `when` | string | Gramática: `${<step>.<campo>} (==\|!=) (true\|false\|<int>\|"<str>")`; `<step>` debe ser un step anterior |
| `budget` | `{tokens?, turns?, minutes?}` enteros ≥1 | |
| `on_fail` | `{retry_with: <step id>, max: 0..=3, context?: [..]}` | `retry_with` existente |
| `on_conflict` | `{role, context?}` | |
| `idempotency` | string | Solo en steps `run` |
| `context` | `[string]` | Artefacto `out` de un step anterior, un `inputs`, o builtin: `diff`, `conflict_diff`, `contracts`, `repo:<path>`, `subtask:${i}`, `files:${…}`, `test_failures:trim(<n>)` |
| `mcp` | `[string]` | Solo en steps `role`/`fanout.step`; cada uno ∈ `allowlist.mcp` |
| `out`, `skill`, `output_schema` | string | |

**Regla SÍ/NO:** cada string de `acceptance` (top-level y por step), con `trim()`, tiene que ser no vacío y terminar en `?`. Si no → `Rule::AcceptanceNotYesNo`.

El validador corre en este orden y **acumula todos** los issues: (1) YAML parseable, (2) JSON Schema, (3) deserialización tipada, (4) reglas semánticas (ids únicos, refs, `when`, context, allowlist, perfil y path, SÍ/NO). Ningún efecto secundario hasta devolver `ValidatedWorkflow`.

Mínimo válido (`crates/maestro-engine/tests/fixtures/valid/minimal.yaml`):
```yaml
name: minimal
profile: personal
acceptance: ["¿El paso hello termina con exit 0?"]
steps:
  - id: hello
    run: git status --short
    out: status.txt
  - id: summarize
    role: summarize
    context: [status.txt]
    mcp: []
    budget: { tokens: 2000, minutes: 2 }
```

### 5.5 SQLite (schema v1, WAL, `foreign_keys=ON`)

```sql
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);       -- schema_version=1, profile=<p>
CREATE TABLE events (
  seq        INTEGER PRIMARY KEY AUTOINCREMENT,
  ts_ms      INTEGER NOT NULL,
  profile    TEXT NOT NULL CHECK (profile IN ('work','personal')),
  project_id TEXT NOT NULL,
  job_id     TEXT,
  step_id    TEXT,
  kind       TEXT NOT NULL,
  payload    TEXT NOT NULL CHECK (json_valid(payload))
);
CREATE INDEX events_project_seq ON events(project_id, seq);
CREATE TRIGGER events_no_update BEFORE UPDATE ON events BEGIN SELECT RAISE(ABORT, 'events are append-only'); END;
CREATE TRIGGER events_no_delete BEFORE DELETE ON events BEGIN SELECT RAISE(ABORT, 'events are append-only'); END;
CREATE TABLE jobs (
  job_id TEXT PRIMARY KEY, project_id TEXT NOT NULL, workflow TEXT NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('queued','running','waiting_approval','verifying','done','blocked','cancelled')),
  created_ms INTEGER NOT NULL, updated_ms INTEGER NOT NULL
);
CREATE TABLE agent_sessions (
  agent TEXT NOT NULL CHECK (agent IN ('claude','agy')), external_id TEXT NOT NULL,
  project_id TEXT NOT NULL, job_id TEXT NOT NULL, step_id TEXT NOT NULL, model TEXT NOT NULL,
  created_ms INTEGER NOT NULL, PRIMARY KEY (agent, external_id)
);
```
Una DB por perfil con columna `project_id` (decisión de Fase 1, ver §11). `jobs` es una proyección: solo cambia dentro de la transacción de un `append` de `JobStatusChanged`. El payload **nunca** contiene prompts completos ni `response_text`: argv redactado, `LogLine` ≤200 chars.

### 5.6 Manifest de fixtures (`tests/fixtures/manifest.toml`)

```toml
[[fixture]]
id = "claude/badmodel"
stdout = "claude/badmodel.jsonl"
stderr = "claude/badmodel.stderr.txt"
agent = "claude"
cli_version = "2.1.332"
requested_model = "no-such-model-xyz"
exit_code = 1
synthetic = false

[[fixture]]
id = "synthetic/claude/quota-429"
stdout = "synthetic/claude/quota-429.jsonl"
agent = "claude"
exit_code = 1
synthetic = true
derived_from = "claude/badmodel.jsonl"
changes = "api_error_status 404→429, api_error_type rate_limit_error"
```
Los 13 fixtures reales no se modifican. Los sintéticos (§8, T4) viven en `tests/fixtures/synthetic/` y se reemplazan por reales cuando se capturen (ADR 0001 §5).

## 6. Errores, mapeo y reglas de comando

### 6.1 Claude (`exit` + stream)
Se evalúa en este orden; la primera regla que matchea gana:
1. `init.apiKeySource` presente y ≠ `"none"` → `PAID_API_REQUIRED` (el supervisor además hace `terminate` apenas ve el `Init`).
2. Stream sin evento `result`, o alguna línea con JSON inválido → `OUTPUT_INVALID`.
3. `exit == 0 && result.is_error == false` → **Success**. (`subtype == "success"` **no alcanza** y no se lee para decidir.)
4. `api_error_status == 404` → `ADAPTER_UNSUPPORTED`.
5. `api_error_status == 429`, o el último `rate_limit_event.rate_limit_info.status != "allowed"` → `QUOTA_EXHAUSTED`.
6. `api_error_status ∈ {401, 403}` → `AUTH_REQUIRED`.
7. `permission_denials` no vacío → `POLICY_DENIED`.
8. Resto → `UNKNOWN`.
Timeout/cancelación del supervisor pisan todo: `TIMEOUT` / `CANCELLED`.

### 6.2 agy
1. Stream sin `result` o JSON inválido → `OUTPUT_INVALID`.
2. `exit == 0 && result.status == "SUCCESS"` → Success, **salvo** que `init.init.model ≠ requested_model` → `ADAPTER_UNSUPPORTED` (fail-closed).
3. `result.status == "ERROR"` y `result.error` empieza con `invalid model selection` → `ADAPTER_UNSUPPORTED`.
4. Cualquier otro caso (otro `ERROR`, exit ≠ 0 con `SUCCESS`, exit 0 con `ERROR`) → `UNKNOWN`. Nunca se infiere `QUOTA_EXHAUSTED` en agy en Fase 1.

### 6.3 Builders
- **Claude:** `claude -p --output-format stream-json --verbose --model <slug> [--max-turns N] --strict-mcp-config --mcp-config <path> [--resume <id>] [--allowedTools …] [--permission-mode default|acceptEdits|plan]`; prompt por **stdin**. `mcp_config == None` → `POLICY_DENIED`. `--permission-mode bypassPermissions` → `POLICY_DENIED`.
- **agy:** `agy -p <prompt> --output-format stream-json --model <slug> --print-timeout <secs> [--conversation <id>]`. Nunca `--effort` (el effort va en el slug), nunca `--mode`. Prompt que empiece con `/model` (tras `trim`) → `POLICY_DENIED`.
- **Prohibidos siempre** (`assert_no_forbidden`, chequeado en el builder **y** de nuevo en el supervisor antes de `spawn`): `-c`, `--continue`, `--dangerously-skip-permissions`, `--yolo`, `bypassPermissions`; para agy además `--effort`, `--mode`.
- **Resume:** solo si `SessionRegistry::is_recorded(agent, id)`; si no → `POLICY_DENIED` sin spawnear. Tras un Success, el supervisor registra `external_session_id`.

### 6.4 Transiciones de estado (job y step)
`queued→running`, `running→{waiting_approval, verifying, done, blocked, cancelled}`, `waiting_approval→{running, blocked, cancelled}`, `verifying→{done, blocked, running}`, `blocked→{queued, cancelled}`. Todo lo demás → `WORKFLOW_INVALID`.

## 7. Concurrencia y procesos

1. Cada hijo se lanza con `process_group(0)`; pid y pgid se registran como `ProcessSpawned` **antes** de leer stdout.
2. El supervisor solo envía señales a pgids que él mismo creó y que siguen vivos en su registro interno. Cualquier otro pid/pgid → `POLICY_DENIED`. Nunca ejecuta `tmux` (denegado en `check_binary` aunque esté en la allowlist) ni se adjunta a procesos ajenos.
3. Timeout: `budget.minutes` (default 30). agy recibe `--print-timeout <minutes*60>` y el supervisor aplica deadline duro `print_timeout + print_timeout_grace_secs`. Claude: deadline duro `minutes*60`.
4. Terminación (timeout o `CancellationToken`): `SIGTERM` al grupo → espera `grace` (5 s) → `SIGKILL` al grupo → `wait()`. Resultado `TIMEOUT` o `CANCELLED`.
5. Semáforos: `AgyPermits` con `max_procs` del perfil (≤3) y `max_agy_per_project` (default 2). Orden de adquisición: proyecto **y después** perfil, ambos cancelables. El permiso vive hasta `wait()` del proceso y se libera en éxito, error, timeout y cancelación (RAII). Claude: semáforo de perfil `claude.max_procs` (default 1).
6. stdout se lee línea a línea (NDJSON) y se pasa al parser en orden; stderr se acumula en un ring de 4 KiB.
7. Store: una conexión detrás de un `Mutex`; las escrituras son transacciones cortas; el supervisor nunca bloquea el loop de la TUI (la TUI lee con `events_for_project(after_seq)`).
8. Tests: `FakeExecutor` para todo lo que involucra adapters; `RealExecutor` solo con scripts `sh` de `crates/maestro-supervisor/tests/scripts/` (sin red, sin `claude`/`agy`, sin `tmux`). `HOME`/XDG siempre en `tempfile`.

## 8. Sub-tasks y grupos de fan-out

Cada archivo pertenece a **un solo** sub-task. `Cargo.lock` no está en ninguna lista: lo regenera el paso de merge después de cada grupo (`cargo generate-lockfile` + `cargo build --offline` si hay vendor). Los fixtures reales de `tests/fixtures/{claude,agy}/` son de solo lectura para todos.

### G0 — base (1 agente; sin dependencias)

**T1 · workspace + core**
- `Cargo.toml` (workspace, `[workspace.dependencies]`, exclude context/tools), `rust-toolchain.toml`
- `crates/maestro-core/Cargo.toml`, `crates/maestro-core/src/{lib,error,ids,profile,config,event,execution,guard,redact}.rs`
- `crates/maestro-core/tests/{errors,guard,config_types,events}.rs`
- borrar `crates/maestro-core/.gitkeep`

### G1 — núcleo paralelo (3 agentes; requiere G0 mergeado)

**T2 · store**
- `crates/maestro-store/Cargo.toml`, `crates/maestro-store/src/{lib,migrate,events,jobs,sessions}.rs`, `crates/maestro-store/src/schema_v1.sql`
- `crates/maestro-store/tests/store.rs`
- borrar `crates/maestro-store/.gitkeep`

**T3 · engine + schema + workflows**
- `crates/maestro-engine/Cargo.toml`, `crates/maestro-engine/src/{lib,model,schema,validate,when,context_ref,plan,state}.rs`
- `crates/maestro-engine/tests/{validate,examples,plan_state}.rs`, `crates/maestro-engine/tests/fixtures/valid/*.yaml`, `crates/maestro-engine/tests/fixtures/invalid/*.yaml`
- `schemas/workflow.schema.json`, `workflows/work/ticket-to-pr.yaml`, `workflows/personal/side-project-feature.yaml`, `docs/workflows.md`
- borrar `crates/maestro-engine/.gitkeep`, `schemas/.gitkeep`, `workflows/work/.gitkeep`, `workflows/personal/.gitkeep`

**T4 · adapters + fixtures sintéticos**
- `crates/maestro-adapters/Cargo.toml`, `crates/maestro-adapters/src/{lib,contract,forbidden,fixtures}.rs`, `crates/maestro-adapters/src/claude/{mod,command,parse}.rs`, `crates/maestro-adapters/src/agy/{mod,command,parse}.rs`
- `crates/maestro-adapters/tests/{claude_cmd,claude_parse,agy_cmd,agy_parse,manifest}.rs`
- `tests/fixtures/manifest.toml`
- `tests/fixtures/synthetic/claude/{exit0-is-error,quota-429,rate-limit-rejected,auth-401,auth-403,api-key-source,truncated,invalid-json}.jsonl`
- `tests/fixtures/synthetic/agy/{error-other,truncated}.jsonl`
- `docs/adapters.md`
- borrar `crates/maestro-adapters/.gitkeep`

### G2 — ejecución y presentación (3 agentes; requiere G1 mergeado)

T5 necesita T4. T6 y T7 solo necesitan G0, pero quedan en G2 para respetar el tope de 3 agentes por grupo.

**T5 · supervisor**
- `crates/maestro-supervisor/Cargo.toml`, `crates/maestro-supervisor/src/{lib,executor,fake,real,process_group,permits,guard,mcp,run}.rs`
- `crates/maestro-supervisor/tests/{replay,permits,process}.rs`, `crates/maestro-supervisor/tests/scripts/{spawn_child_and_sleep,trap_term,stream_fixture}.sh`
- borrar `crates/maestro-supervisor/.gitkeep`

**T6 · router + perfiles**
- `crates/maestro-router/Cargo.toml`, `crates/maestro-router/src/{lib,config,resolve}.rs`
- `crates/maestro-router/tests/{router,profile_assets}.rs`
- `profiles/work/{profile.toml,router.yaml,theme.toml,allowlist.toml}`, `profiles/personal/{profile.toml,router.yaml,theme.toml,allowlist.toml}`
- borrar `crates/maestro-router/.gitkeep`, `profiles/work/.gitkeep`, `profiles/personal/.gitkeep`

**T7 · TUI**
- `crates/maestro-tui/Cargo.toml`, `crates/maestro-tui/src/{lib,app,keymap,projection,session,theme,picker,demo}.rs`, `crates/maestro-tui/src/widgets/{mod,frame,tabs,agents,workflow,log,tokens,approvals,dialogs}.rs`
- `crates/maestro-tui/tests/{keymap,projection,session,snapshots}.rs`, `crates/maestro-tui/tests/snapshots/*.snap`
- borrar `crates/maestro-tui/.gitkeep`

### G3 — integración (1 agente; requiere G2 mergeado)

**T8 · cli + e2e**
- `crates/maestro-cli/Cargo.toml`, `crates/maestro-cli/src/{main,args,paths,config_loader,project_cmd,validate_cmd,tui_runner}.rs`
- `crates/maestro-cli/tests/{config,cli,e2e}.rs`, `crates/maestro-cli/tests/snapshots/*.snap`
- `projects/examples/work-example.yaml`
- `docs/architecture.md`, `README.md`
- borrar `crates/maestro-cli/.gitkeep`

Grafo: `G0 → G1 → G2 → G3`. Un grupo arranca solo cuando el anterior está mergeado con `cargo test --workspace` en verde.

## 9. Plan de tests (TDD: rojo → verde → refactor)

Cada sub-task escribe primero sus tests (deben fallar por la razón esperada, no por no compilar más allá de stubs de firma), después el código mínimo, después refactor. El orden de la lista es el orden rojo→verde. Fixtures: rutas relativas a `tests/fixtures/`; "sint." = sintético de T4; "—" = sin fixture.

### T1 · maestro-core (13)
| # | Test | Fixture |
|---|---|---|
| 1 | `error_code_serializes_screaming_snake` | — |
| 2 | `error_code_roundtrip_all_variants` | — |
| 3 | `only_quota_exhausted_is_fallback_eligible` | — |
| 4 | `profile_from_str_accepts_only_work_and_personal` | — |
| 5 | `profile_config_rejects_agy_max_procs_above_3` | — |
| 6 | `project_config_rejects_max_agy_per_project_above_max_procs` | — |
| 7 | `project_config_parses_repo_example` | `projects/examples/maestro.yaml` |
| 8 | `guard_rejects_allowlist_of_other_profile` | — |
| 9 | `guard_rejects_project_of_other_profile` | — |
| 10 | `guard_rejects_workflow_path_outside_profile_dirs` | — |
| 11 | `guard_rejects_binary_and_mcp_not_allowlisted_and_always_tmux` | — |
| 12 | `redacted_argv_replaces_prompt_with_sha256` | — |
| 13 | `event_envelope_json_roundtrip_all_kinds` | — |

### T2 · maestro-store (11)
| # | Test | Fixture |
|---|---|---|
| 1 | `open_creates_schema_v1_and_meta_profile` | — |
| 2 | `open_rejects_db_of_other_profile` | — |
| 3 | `append_assigns_monotonic_seq` | — |
| 4 | `update_on_events_is_rejected` | — |
| 5 | `delete_on_events_is_rejected` | — |
| 6 | `append_rejects_envelope_of_other_profile` | — |
| 7 | `job_status_projection_follows_events_in_same_tx` | — |
| 8 | `job_invalid_transition_is_rejected_and_not_appended` | — |
| 9 | `events_for_project_filters_project_and_after_seq` | — |
| 10 | `recorded_session_true_only_for_recorded_and_same_agent` | — |
| 11 | `appends_from_threads_are_serialized_without_gaps` | — |

### T3 · maestro-engine (22)
| # | Test | Fixture |
|---|---|---|
| 1 | `schema_file_is_valid_draft_2020_12` | `schemas/workflow.schema.json` |
| 2 | `minimal_workflow_is_valid` | `valid/minimal.yaml` |
| 3 | `repo_example_workflows_are_valid` (allowlist de test inline) | `workflows/**/*.yaml` |
| 4 | `rejects_unknown_field` | `invalid/unknown-field.yaml` |
| 5 | `rejects_step_with_two_kinds` | `invalid/run-and-role.yaml` |
| 6 | `rejects_step_without_kind` | `invalid/no-kind.yaml` |
| 7 | `rejects_duplicate_step_ids` | `invalid/dup-ids.yaml` |
| 8 | `rejects_unknown_role` | `invalid/bad-role.yaml` |
| 9 | `rejects_fanout_max_above_3_and_missing_nested_step` | `invalid/fanout.yaml` |
| 10 | `rejects_when_bad_syntax_and_forward_reference` | `invalid/when.yaml` |
| 11 | `rejects_on_fail_unknown_retry_with_and_max_above_3` | `invalid/on-fail.yaml` |
| 12 | `rejects_budget_zero` | `invalid/budget-zero.yaml` |
| 13 | `rejects_idempotency_on_non_run_step` | `invalid/idempotency.yaml` |
| 14 | `rejects_mcp_on_run_step_and_not_allowlisted` | `invalid/mcp.yaml` |
| 15 | `rejects_run_binary_not_allowlisted` | `invalid/binary.yaml` |
| 16 | `rejects_context_ref_to_unknown_artifact` | `invalid/context.yaml` |
| 17 | `accepts_builtin_context_refs` | `valid/builtin-context.yaml` |
| 18 | `rejects_acceptance_not_ending_in_question_mark_or_blank` | `invalid/acceptance.yaml` |
| 19 | `rejects_workflow_of_other_profile` | `invalid/other-profile.yaml` |
| 20 | `collects_all_issues_with_json_pointers` | `invalid/many.yaml` |
| 21 | `plan_keeps_declaration_order_and_parsed_when` | `valid/builtin-context.yaml` |
| 22 | `transition_table_matches_spec` | — |

### T4 · maestro-adapters (30)
| # | Test | Fixture |
|---|---|---|
| 1 | `manifest_lists_every_fixture_file_and_marks_synthetic` | `manifest.toml` |
| 2 | `claude_cmd_always_has_strict_mcp_config_and_mcp_config` | — |
| 3 | `claude_cmd_without_mcp_config_is_policy_denied` | — |
| 4 | `claude_cmd_is_print_stream_json_verbose_with_prompt_on_stdin` | — |
| 5 | `claude_cmd_resume_only_with_recorded_session` | — |
| 6 | `claude_cmd_rejects_bypass_permission_mode` | — |
| 7 | `forbidden_tokens_never_appear_in_any_built_command` | — |
| 8 | `claude_ok_is_success_with_model_session_usage` | `claude/ok.jsonl` |
| 9 | `claude_ok_strict_mcp_is_success` | `claude/ok-strict-mcp.jsonl` |
| 10 | `claude_resume_keeps_session_id` | `claude/resume.jsonl` |
| 11 | `claude_rate_limit_event_becomes_quota_snapshot` | `claude/ok.jsonl` |
| 12 | `claude_total_cost_is_list_price_equivalent` | `claude/ok.jsonl` |
| 13 | `claude_badmodel_with_subtype_success_is_adapter_unsupported` | `claude/badmodel.jsonl` + `.stderr.txt` |
| 14 | `claude_exit0_with_is_error_is_failure` | sint. `exit0-is-error` |
| 15 | `claude_429_is_quota_exhausted` | sint. `quota-429` |
| 16 | `claude_rate_limit_status_not_allowed_is_quota_exhausted` | sint. `rate-limit-rejected` |
| 17 | `claude_401_is_auth_required` | sint. `auth-401` |
| 18 | `claude_403_is_auth_required` | sint. `auth-403` |
| 19 | `claude_api_key_source_not_none_is_paid_api_required` | sint. `api-key-source` |
| 20 | `claude_truncated_stream_is_output_invalid` | sint. `truncated` |
| 21 | `claude_invalid_json_line_is_output_invalid` | sint. `invalid-json` |
| 22 | `agy_cmd_has_print_stream_json_model_and_print_timeout` | — |
| 23 | `agy_cmd_never_emits_continue_c_skip_permissions_effort_or_mode` | — |
| 24 | `agy_cmd_rejects_slash_model_prompt` | — |
| 25 | `agy_cmd_resume_only_with_recorded_conversation` | — |
| 26 | `agy_neon_and_hydrogen_ok_are_success_with_usage` | `agy/neon-xhigh-ok.jsonl`, `agy/hydrogen-medium-ok.jsonl` |
| 27 | `agy_resume_and_concurrent_keep_and_differ_conversation_ids` | `agy/resume-conversation.jsonl`, `agy/concurrent-{1,2,3}.jsonl` |
| 28 | `agy_badmodel_is_adapter_unsupported` | `agy/badmodel.jsonl` + `.stderr.txt` |
| 29 | `agy_other_error_and_exit_mismatch_are_unknown` | sint. `agy/error-other`; `agy/neon-xhigh-ok.jsonl` con exit 1 |
| 30 | `agy_model_mismatch_or_truncated_fail_closed` | `agy/neon-xhigh-ok.jsonl` (pedido hydrogen); sint. `agy/truncated` |

### T5 · maestro-supervisor (16)
| # | Test | Fixture |
|---|---|---|
| 1 | `fake_executor_replays_lines_in_order` | `claude/ok.jsonl` |
| 2 | `run_claude_ok_appends_spawn_init_usage_quota_finished` | `claude/ok.jsonl` |
| 3 | `run_claude_ok_records_session_for_resume` | `claude/ok.jsonl` |
| 4 | `run_agy_badmodel_returns_adapter_unsupported_once` | `agy/badmodel.jsonl` |
| 5 | `run_claude_paid_key_source_terminates_early` | sint. `api-key-source` |
| 6 | `guard_blocks_forbidden_tokens_before_spawn` (spawn_count == 0) | — |
| 7 | `guard_blocks_non_allowlisted_and_tmux_binary` | — |
| 8 | `writes_step_mcp_config_with_only_declared_servers_0600` | — |
| 9 | `agy_permits_cap_profile_at_max_procs` (5 runs, pico = 3, tiempo pausado) | `agy/concurrent-{1,2,3}.jsonl`, `agy/hydrogen-medium-ok.jsonl`, `agy/neon-xhigh-ok.jsonl` |
| 10 | `agy_permits_cap_project_at_max_agy_per_project` | `agy/concurrent-1.jsonl` |
| 11 | `permits_released_on_failure_timeout_and_cancel` | `agy/badmodel.jsonl` |
| 12 | `claude_permits_serialize_llm_steps` | `claude/ok.jsonl` |
| 13 | `real_timeout_kills_whole_process_group` | script `spawn_child_and_sleep.sh` |
| 14 | `real_cancel_returns_cancelled_and_kills_group` | script `spawn_child_and_sleep.sh` |
| 15 | `real_sigkill_after_grace_when_term_ignored` | script `trap_term.sh` |
| 16 | `never_signals_unowned_pgid_and_agy_deadline_is_print_timeout_plus_grace` | — |

### T6 · maestro-router (8)
| # | Test | Fixture |
|---|---|---|
| 1 | `repo_router_yaml_parses_both_profiles` | `profiles/*/router.yaml` |
| 2 | `resolve_alias_returns_configured_slug` | — |
| 3 | `resolve_unknown_alias_is_adapter_unsupported` | — |
| 4 | `primary_is_first_candidate_and_grok_unsupported` | — |
| 5 | `may_fallback_true_only_for_quota_exhausted` | — |
| 6 | `router_rejects_fallback_on_other_than_quota_and_missing_forbidden_flags` | — |
| 7 | `profile_allowlist_theme_toml_parse_both_profiles` | `profiles/*/*.toml` |
| 8 | `profile_assets_contain_no_secret_patterns` | `profiles/**` |

### T7 · maestro-tui (24)
| # | Test | Fixture |
|---|---|---|
| 1 | `prefix_then_digit_goes_to_tab` | — |
| 2 | `digit_without_prefix_is_passthrough` | — |
| 3 | `prefix_n_p_cycle_with_wrap` | — |
| 4 | `prefix_tab_returns_to_last` | — |
| 5 | `prefix_w_c_comma_open_picker_create_rename` | — |
| 6 | `prefix_x_confirms_when_jobs_alive_and_closes_when_idle` | — |
| 7 | `prefix_z_toggles_zoom` | — |
| 8 | `prefix_a_sends_literal_ctrl_a` | — |
| 9 | `unknown_key_or_esc_after_prefix_cancels_prefix` | — |
| 10 | `ctrl_b_is_never_consumed` | — |
| 11 | `projection_folds_events_of_one_project_only` | demo |
| 12 | `projection_badges_running_approvals_failed_done_idle` | demo |
| 13 | `picker_fuzzy_filters_by_name_and_repo` | — |
| 14 | `snapshot_personal_shell_three_tabs` | demo |
| 15 | `snapshot_work_frame_uses_amber_accent` | demo |
| 16 | `snapshot_personal_frame_uses_teal_accent` | demo |
| 17 | `snapshot_tab_bar_badges` | demo |
| 18 | `snapshot_approvals_bar_shows_background_project` | demo |
| 19 | `snapshot_tokens_panel_from_usage_events` | demo |
| 20 | `snapshot_zoom_picker_and_close_dialog` | demo |
| 21 | `session_roundtrip_preserves_tabs_order_active_last` | — |
| 22 | `session_missing_or_corrupt_defaults_and_backs_up` | — |
| 23 | `session_of_other_profile_is_profile_mismatch` | — |
| 24 | `session_drops_unknown_tabs_and_writes_atomically` | — |

Snapshots: `ratatui::backend::TestBackend` 100×30, `insta::assert_snapshot!` del buffer + aserción del `fg` de la celda (0,0) contra `theme.accent`.

### T8 · maestro-cli (12)
| # | Test | Fixture |
|---|---|---|
| 1 | `cli_requires_profile_flag` | — |
| 2 | `paths_are_profile_scoped_under_xdg` | — |
| 3 | `config_loads_embedded_profile_defaults` | `profiles/*` |
| 4 | `user_overlay_deep_merges_router_models` | tempdir |
| 5 | `overlay_cannot_change_profile_name` | tempdir |
| 6 | `session_never_reads_other_profile_config_dir` | tempdir |
| 7 | `project_of_other_profile_is_rejected` | `projects/examples/work-example.yaml` |
| 8 | `repo_workflows_validate_against_real_allowlists` | `workflows/**`, `profiles/*/allowlist.toml` |
| 9 | `validate_cmd_exits_2_and_lists_issues` | `crates/maestro-engine/tests/fixtures/invalid/many.yaml` |
| 10 | `invalid_workflow_never_reaches_executor` (spawn_count == 0) | `invalid/many.yaml` |
| 11 | `e2e_claude_fixture_to_store_to_tui_snapshot` | `claude/ok.jsonl` |
| 12 | `demo_mode_renders_without_spawning_processes` | demo |

**Total: 136 tests** (13 + 11 + 22 + 30 + 16 + 8 + 24 + 12).

## 10. Definition of Done

- `cargo build --workspace` y `cargo test --workspace` en verde sin red (con `CARGO_NET_OFFLINE=true` tras el primer fetch) y sin `claude`/`agy` en el `PATH`.
- `cargo clippy --workspace -- -D warnings` y `cargo fmt --check` limpios.
- Sin `todo!()`, `unimplemented!()`, `// TODO` ni `unwrap()` fuera de tests.
- `gitleaks detect --no-banner` sin hallazgos.
- Los 136 tests de §9 existen con esos nombres y pasan; los snapshots están commiteados.
- `maestro --profile personal --demo` abre la TUI con datos falsos y `Ctrl-a` funciona; `maestro --profile personal validate workflows/personal/side-project-feature.yaml` sale con 0.
- `docs/adapters.md`, `docs/workflows.md`, `docs/architecture.md` actualizados y esta spec aprobada.

## 11. Riesgos y preguntas abiertas

1. **Unidad de `--print-timeout`** en agy 1.5.11 no está confirmada (se asume segundos). Verificar con `agy --help` y dejarlo en `docs/adapters.md`.
2. **`rate_limit_info.status`** puede valer algo como `allowed_warning`. Se aplica ADR 0001 literal (`!= allowed` → cupo) **solo cuando el paso ya falló**; confirmar con un fixture real.
3. **Fixtures de cupo, auth y paid son sintéticos.** El parser es fail-closed; reemplazarlos por reales cuando ocurran (ADR §5). agy nunca devuelve `QUOTA_EXHAUSTED` en Fase 1.
4. **MCP en agy — DECIDIDO (t252u):** no hay flag equivalente a `--strict-mcp-config`; `mcp:` en un paso ruteado a agy produce **solo un warning** de validación, nunca un rechazo.
5. **Prompt de agy en argv** queda visible en `ps`. ¿Probar `--input-format stream-json` por stdin en Fase 2?
6. **Una DB por perfil con columna `project_id` — DECIDIDO (t252u).** Reemplaza el `projects/<id>/` por proyecto de §7b de la propuesta.
7. **Pedidos de permiso en headless** no observados: Fase 1 solo mapea `permission_denials` a `POLICY_DENIED`; `waiting_approval` real queda para Fase 2.
8. Snapshots de TUI sensibles al ancho de glifos Unicode (◉ ⚑): fijar ancho con `unicode-width` y no usar Nerd Font en tests.
9. `Cargo.lock` en merges paralelos: se regenera en el merge de cada grupo; si un agente necesita un crate nuevo, lo pide y se agrega a T1 por un PR aparte.

## 12. Criterios de aceptación (SÍ/NO)

1. ¿`cargo test --workspace` pasa sin acceso a red y sin `claude` ni `agy` instalados?
2. ¿Ningún test lanza un proceso `claude`, `agy` o `tmux`?
3. ¿El workspace contiene solo los crates de §3 y `maestro-context`/`maestro-tools` quedan fuera?
4. ¿Una sesión `--profile personal` rechaza un proyecto con `profile: work`, y viceversa?
5. ¿Una sesión de un perfil nunca lee el directorio `~/.config/maestro/` del otro perfil?
6. ¿Un workflow que usa un binario o un MCP fuera de la allowlist del perfil falla la validación?
7. ¿Un workflow con error de esquema devuelve todos sus issues con JSON Pointer antes de que se ejecute cualquier paso?
8. ¿El validador rechaza un criterio de `acceptance` que no termina en `?`?
9. ¿`schemas/workflow.schema.json` valida los dos workflows de ejemplo del repo?
10. ¿Un `UPDATE` o `DELETE` sobre `events` es rechazado por SQLite?
11. ¿Abrir la DB de un perfil con el otro perfil falla con `PROFILE_MISMATCH`?
12. ¿El event log nunca guarda el prompt completo ni la respuesta completa del modelo?
13. ¿El fixture `claude/badmodel.jsonl` (subtype `success`, `is_error: true`, exit 1) se clasifica como `ADAPTER_UNSUPPORTED`?
14. ¿Un 429 o un `rate_limit_info.status` distinto de `allowed` en un paso fallido de Claude da `QUOTA_EXHAUSTED`?
15. ¿Un 401 o 403 de Claude da `AUTH_REQUIRED` y `may_fallback` devuelve `false`?
16. ¿Un `ERROR` de agy que no es de modelo se clasifica como `UNKNOWN`?
17. ¿El slug inválido de agy (`agy/badmodel.jsonl`) se clasifica como `ADAPTER_UNSUPPORTED`?
18. ¿Todo comando de Claude construido incluye `--strict-mcp-config --mcp-config <path>`?
19. ¿Ningún comando construido contiene `-c`, `--continue`, `--dangerously-skip-permissions` ni `bypassPermissions`?
20. ¿Ningún comando de agy contiene `--effort`, `--mode` ni un prompt que empiece con `/model`?
21. ¿Un resume con un id que Maestro no registró se rechaza sin lanzar ningún proceso?
22. ¿Con 5 pedidos agy simultáneos nunca hay más de 3 procesos vivos en el perfil ni más de 2 por proyecto?
23. ¿Un timeout o una cancelación matan todo el grupo de procesos del hijo, incluidos sus nietos?
24. ¿El supervisor rechaza enviar señales a un pgid que no lanzó él?
25. ¿`Ctrl-a 1…9`, `n`, `p`, `Tab`, `w`, `c`, `,`, `x`, `z` y `a` producen la acción documentada en §4.7?
26. ¿`Ctrl-b` pasa sin ser consumido por Maestro?
27. ¿El color del marco es ámbar en `work` y verde agua en `personal` en los snapshots?
28. ¿Al cerrar y reabrir, la TUI restaura las mismas tabs, el mismo orden y el mismo proyecto activo?
29. ¿Los paneles agents, workflow, log, tokens y approvals se dibujan solo a partir de eventos del event log?
30. ¿Cada archivo de §8 pertenece a un único sub-task?
31. ¿El repo pasa gitleaks sin hallazgos y `profiles/` no contiene secretos ni IDs?
32. ¿Un `init.apiKeySource` distinto de `none` corta el paso de Claude con `PAID_API_REQUIRED`, antes de que termine?
33. ¿El prompt de Claude se pasa por stdin y se verificó que `claude -p` lo acepta así antes de cerrar T4?

## 13. Revisión del borrador (26/11, antes de aprobar)

1. **Alcance ampliado a propósito:** el plan de la propuesta (§11) dejaba la Fase 1 en core, store y engine con un executor falso. Esta spec suma, por pedido de Nico (t251u), los parsers y builders de los adapters (de la Fase 2 y la 3), el supervisor contra fixtures (Fase 2) y la TUI con tabs y `Ctrl-a` (Fase 4b), siempre sin llamadas reales a modelos. Cuando se apruebe, hay que actualizar §11 de la propuesta.
2. **Riesgo 1 resuelto en parte:** en la Fase 0, `--print-timeout 150s` funcionó (la ayuda dice "default 0s"), así que acepta duraciones con unidad. El builder tiene que emitir `<n>s`.
3. **Prompt por stdin:** la Fase 0 pasó el prompt como argumento, no por stdin. El criterio 33 obliga a verificarlo. Si no funciona, se vuelve al argumento, con el riesgo de que quede visible en `ps` (igual que el riesgo 5 de agy).
4. **Criterio 32 agregado:** el fixture sintético `api-key-source` necesitaba un criterio SÍ/NO explícito, porque la regla "solo suscripción" es dura.
5. **Fan-out:** G1 y G2 tienen 3 sub-tasks cada uno, y ningún archivo aparece en dos sub-tasks. Eso respeta `agy.max_procs: 3`. `README.md` y `docs/architecture.md` quedan solo en T8.
6. **Decidido por Nico (t252u):** una DB SQLite por perfil con `project_id` (riesgo 6) y `mcp:` en pasos de agy = solo warning (riesgo 4). Spec **aprobada** el 26/11.
7. **Permisos de agy en headless (observado el 26/11):** `write_file` dentro del cwd se permite con `request-review`; `run_command` se **auto-deniega** (step `state: ERROR`, `error.type: TOOL_ERROR`, `result.denied_actions: [{action: command}]` con `status: SUCCESS`, y stderr explica el deny). El parser debe tratar `denied_actions` no vacío como `POLICY_DENIED`/`waiting_approval`, no como éxito. Fixture: `tests/fixtures/agy/permission-denied-command.jsonl`.
