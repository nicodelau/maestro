use std::fs;
use std::path::{Path, PathBuf};

use maestro_core::{
    now_ms, sha256_hex, ErrorCode, Event, EventEnvelope, EventSink, JobId, MaestroError, Profile,
    ProjectId, Result, StepId,
};
use serde::{Deserialize, Serialize};

use crate::exec::shell::resolve_with_existing_ancestor;

pub const RUN_STDOUT_MAX_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointContextItem {
    #[serde(rename = "ref")]
    pub item_ref: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointPrevious {
    pub agent: String,
    pub model: String,
    pub code: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub version: u32,
    pub job: String,
    pub step: String,
    pub role: String,
    pub attempt: u32,
    pub prompt_version: String,
    pub context: Vec<CheckpointContextItem>,
    pub previous: Option<CheckpointPrevious>,
}

pub fn ensure_job_dir(repo_root: &Path, job: &JobId) -> Result<PathBuf> {
    let maestro_dir = repo_root.join(".maestro");
    fs::create_dir_all(&maestro_dir).map_err(|err| {
        MaestroError::new(
            ErrorCode::Unknown,
            format!("failed to create .maestro directory: {err}"),
        )
    })?;

    let gitignore_path = maestro_dir.join(".gitignore");
    if !gitignore_path.exists() {
        fs::write(&gitignore_path, "*\n").map_err(|err| {
            MaestroError::new(
                ErrorCode::Unknown,
                format!("failed to create .maestro/.gitignore: {err}"),
            )
        })?;
    }

    let job_dir = maestro_dir.join(job.as_str());
    fs::create_dir_all(job_dir.join("checkpoints")).map_err(|err| {
        MaestroError::new(
            ErrorCode::Unknown,
            format!("failed to create job artifact directory: {err}"),
        )
    })?;

    Ok(job_dir)
}

pub struct WriteArtifactParams<'a> {
    pub repo_root: &'a Path,
    pub job: &'a JobId,
    pub step: &'a StepId,
    pub profile: Profile,
    pub project: &'a ProjectId,
    pub rel_name: &'a str,
    pub content: &'a [u8],
    pub sink: &'a dyn EventSink,
}

pub fn write_artifact(params: WriteArtifactParams<'_>) -> Result<PathBuf> {
    let job_dir = ensure_job_dir(params.repo_root, params.job)?;
    let target = job_dir.join(params.rel_name);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|err| {
            MaestroError::new(
                ErrorCode::Unknown,
                format!("failed to create artifact parent directory: {err}"),
            )
        })?;
    }
    fs::write(&target, params.content).map_err(|err| {
        MaestroError::new(
            ErrorCode::Unknown,
            format!("failed to write artifact '{}': {err}", target.display()),
        )
    })?;

    let text_for_hash = String::from_utf8_lossy(params.content);
    let sha256 = sha256_hex(&text_for_hash);
    let bytes = u64::try_from(params.content.len()).unwrap_or(u64::MAX);
    let rel_path = format!(".maestro/{}/{}", params.job.as_str(), params.rel_name);

    params.sink.append(EventEnvelope {
        seq: None,
        ts_ms: now_ms(),
        profile: params.profile,
        project: params.project.clone(),
        job: Some(params.job.clone()),
        step: Some(params.step.clone()),
        event: Event::ArtifactWritten {
            rel_path,
            sha256,
            bytes,
        },
    })?;

    Ok(target)
}

pub fn validate_json_output(
    out_name: &str,
    content: &str,
    output_schema: Option<&str>,
    repo_root: &Path,
) -> Result<()> {
    if !out_name.ends_with(".json") {
        return Ok(());
    }

    let json_val: serde_json::Value = serde_json::from_str(content).map_err(|err| {
        MaestroError::new(
            ErrorCode::OutputInvalid,
            format!("output '{out_name}' is not valid JSON: {err}"),
        )
    })?;

    if let Some(schema_rel) = output_schema {
        let canon_repo = fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf());
        let schema_path = resolve_with_existing_ancestor(&repo_root.join(schema_rel));
        if !schema_path.starts_with(&canon_repo) {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                format!("output_schema '{schema_rel}' resolves outside repo root"),
            ));
        }

        let schema_raw = fs::read_to_string(&schema_path).map_err(|err| {
            MaestroError::new(
                ErrorCode::OutputInvalid,
                format!("failed to read output_schema '{schema_rel}': {err}"),
            )
        })?;
        let schema_val: serde_json::Value = serde_json::from_str(&schema_raw).map_err(|err| {
            MaestroError::new(
                ErrorCode::OutputInvalid,
                format!("invalid JSON in output_schema '{schema_rel}': {err}"),
            )
        })?;
        let validator = jsonschema::validator_for(&schema_val).map_err(|err| {
            MaestroError::new(
                ErrorCode::OutputInvalid,
                format!("invalid JSON Schema '{schema_rel}': {err}"),
            )
        })?;

        if let Err(err) = validator.validate(&json_val) {
            return Err(MaestroError::new(
                ErrorCode::OutputInvalid,
                format!("output '{out_name}' failed schema validation: {err}"),
            ));
        }
    }

    Ok(())
}

pub fn write_checkpoint(
    repo_root: &Path,
    job: &JobId,
    step: &StepId,
    profile: Profile,
    project: &ProjectId,
    checkpoint: &Checkpoint,
    sink: &dyn EventSink,
) -> Result<PathBuf> {
    let rel_name = format!("checkpoints/{}-{}.json", step.as_str(), checkpoint.attempt);
    let json = serde_json::to_string_pretty(checkpoint).map_err(|err| {
        MaestroError::new(
            ErrorCode::Unknown,
            format!("failed to serialize checkpoint: {err}"),
        )
    })?;
    write_artifact(WriteArtifactParams {
        repo_root,
        job,
        step,
        profile,
        project,
        rel_name: &rel_name,
        content: json.as_bytes(),
        sink,
    })
}
