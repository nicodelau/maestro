use std::fmt;
use std::sync::Arc;

use maestro_core::{ErrorCode, MaestroError, Result};
use serde_json::Value;

use crate::adf::{adf_to_markdown, extract_acceptance_section};
use crate::config::{validate_cloud_id, validate_email, validate_site, JiraAuth, JiraConfig};
use crate::models::{JiraField, JiraIssue, JiraIssueSummary};
use crate::transport::{validate_request_url, HttpTransport, UreqTransport};

/// Maximum results requested per JQL search (spec 0004 §4.1).
pub const SEARCH_MAX_RESULTS: usize = 50;

/// Read-only Jira Cloud REST v3 client (spec 0004 §4.1, §10 E4/E14, §11.6).
pub struct JiraClient {
    cfg: JiraConfig,
    token: String,
    transport: Arc<dyn HttpTransport>,
}

impl fmt::Debug for JiraClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JiraClient")
            .field("cfg", &self.cfg)
            .field("token", &"***")
            .finish()
    }
}

impl JiraClient {
    /// Creates a client backed by the real HTTPS-only [`UreqTransport`].
    pub fn new(cfg: JiraConfig, token: impl Into<String>) -> Self {
        let transport = Arc::new(UreqTransport::for_config(&cfg));
        Self::with_transport(cfg, token, transport)
    }

    /// Creates a client with a custom/mock [`HttpTransport`].
    pub fn with_transport(
        cfg: JiraConfig,
        token: impl Into<String>,
        transport: Arc<dyn HttpTransport>,
    ) -> Self {
        Self {
            cfg,
            token: token.into(),
            transport,
        }
    }

    pub fn config(&self) -> &JiraConfig {
        &self.cfg
    }

    /// Searches issues via `GET /rest/api/3/search/jql` (up to 50 results).
    pub fn search(&self, jql: &str) -> Result<Vec<JiraIssueSummary>> {
        let trimmed_jql = jql.trim();
        if trimmed_jql.is_empty() {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                "la consulta JQL no puede estar vacía",
            ));
        }

        let mut fields = "summary,status,issuetype,priority,updated,description".to_string();
        if let Some(ref ac_field) = self.cfg.acceptance_field {
            fields.push(',');
            fields.push_str(ac_field);
        }

        let url = format!(
            "{}/rest/api/3/search/jql?jql={}&fields={}&maxResults={SEARCH_MAX_RESULTS}",
            self.validated_base_url()?,
            percent_encode_query(trimmed_jql),
            percent_encode_query(&fields),
        );

        let json = self.get_json(&url)?;
        parse_search_response(&json)
    }

    /// Searches issues using the configured or project-derived default JQL.
    pub fn search_default(&self) -> Result<Vec<JiraIssueSummary>> {
        let jql = self.cfg.default_jql();
        self.search(&jql)
    }

    /// Fetches a single issue via `GET /rest/api/3/issue/{key}`, enforcing key regex and
    /// `projects` filter (spec 0004 §10 E14).
    pub fn issue(&self, key: &str) -> Result<JiraIssue> {
        self.cfg.check_issue_key(key)?;

        let mut fields = "summary,description".to_string();
        if let Some(ref ac_field) = self.cfg.acceptance_field {
            fields.push(',');
            fields.push_str(ac_field);
        }

        let url = format!(
            "{}/rest/api/3/issue/{key}?fields={}",
            self.validated_base_url()?,
            percent_encode_query(&fields),
        );

        let json = self.get_json(&url)?;
        parse_issue_response(&json, key, self.cfg.acceptance_field.as_deref())
    }

    /// Lists all Jira fields via `GET /rest/api/3/field`.
    pub fn fields(&self) -> Result<Vec<JiraField>> {
        let url = format!("{}/rest/api/3/field", self.validated_base_url()?);
        let json = self.get_json(&url)?;
        parse_fields_response(&json)
    }

    /// Lists Jira fields whose name matches `criterio` or `acceptance` (case-insensitive, D19).
    pub fn acceptance_fields(&self) -> Result<Vec<JiraField>> {
        let all = self.fields()?;
        Ok(filter_acceptance_fields(&all))
    }

    fn validated_base_url(&self) -> Result<String> {
        validate_site(&self.cfg.site)?;
        validate_email(&self.cfg.email)?;
        if let JiraAuth::Scoped { ref cloud_id } = self.cfg.auth {
            validate_cloud_id(cloud_id)?;
        }
        Ok(self.cfg.base_url())
    }

    fn get_json(&self, url: &str) -> Result<Value> {
        let token = self.token.trim();
        if token.is_empty() || token.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                "token de Jira vacío o inválido",
            ));
        }

        let allowed = self.cfg.allowed_target();
        validate_request_url(url, &allowed)?;

        let creds = format!("{}:{token}", self.cfg.email);
        let basic_val = format!("Basic {}", base64_encode(creds.as_bytes()));
        let headers = vec![
            ("Authorization".to_string(), basic_val.clone()),
            ("Accept".to_string(), "application/json".to_string()),
        ];

        let resp = self
            .transport
            .get(url, &headers)
            .map_err(|err| scrub_secret_error(err, token, &basic_val))?;

        match resp.status {
            200..=299 => serde_json::from_str::<Value>(&resp.body).map_err(|err| {
                MaestroError::new(
                    ErrorCode::OutputInvalid,
                    format!("respuesta JSON inválida de Jira: {err}"),
                )
            }),
            300..=399 => Err(MaestroError::new(
                ErrorCode::Network,
                format!(
                    "redirect HTTP {} bloqueado por política de Jira",
                    resp.status
                ),
            )),
            401 | 403 => Err(MaestroError::new(
                ErrorCode::AuthRequired,
                format!("autenticación rechazada por Jira (HTTP {})", resp.status),
            )),
            404 => Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                "recurso no encontrado en Jira (HTTP 404)",
            )),
            status => Err(MaestroError::new(
                ErrorCode::Network,
                format!("Jira devolvió HTTP {status}"),
            )),
        }
    }
}

/// Filters Jira fields matching `criterio` or `acceptance` (case-insensitive).
pub fn filter_acceptance_fields(fields: &[JiraField]) -> Vec<JiraField> {
    fields
        .iter()
        .filter(|field| {
            let lower = field.name.to_lowercase();
            lower.contains("criterio") || lower.contains("acceptance")
        })
        .cloned()
        .collect()
}

fn parse_search_response(json: &Value) -> Result<Vec<JiraIssueSummary>> {
    let issues = json
        .get("issues")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            MaestroError::new(
                ErrorCode::OutputInvalid,
                "respuesta de búsqueda de Jira sin array 'issues'",
            )
        })?;

    let mut out = Vec::with_capacity(issues.len());
    for item in issues {
        let key = item
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if key.is_empty() {
            continue;
        }
        let fields = item.get("fields").unwrap_or(&Value::Null);
        out.push(JiraIssueSummary {
            key,
            kind: nested_name(fields, "issuetype"),
            status: nested_name(fields, "status"),
            priority: nested_name(fields, "priority"),
            summary: fields
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            updated: fields
                .get("updated")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        });
    }
    Ok(out)
}

fn parse_issue_response(
    json: &Value,
    requested_key: &str,
    acceptance_field: Option<&str>,
) -> Result<JiraIssue> {
    let fields = json
        .get("fields")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            MaestroError::new(
                ErrorCode::OutputInvalid,
                "respuesta de ticket de Jira sin objeto 'fields'",
            )
        })?;

    let key = json
        .get("key")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(requested_key)
        .to_string();

    let summary = fields
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let description_md = fields
        .get("description")
        .map(render_field_value)
        .unwrap_or_default();

    let from_custom_field = acceptance_field
        .and_then(|field_id| fields.get(field_id))
        .map(render_field_value)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let acceptance_md = from_custom_field.or_else(|| extract_acceptance_section(&description_md));

    Ok(JiraIssue {
        key,
        summary,
        description_md,
        acceptance_md,
    })
}

fn parse_fields_response(json: &Value) -> Result<Vec<JiraField>> {
    let items = json.as_array().ok_or_else(|| {
        MaestroError::new(
            ErrorCode::OutputInvalid,
            "respuesta de /rest/api/3/field no es un array JSON",
        )
    })?;

    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        out.push(JiraField {
            id: id.to_string(),
            name: name.to_string(),
        });
    }
    Ok(out)
}

fn nested_name(fields: &Value, key: &str) -> String {
    fields
        .get(key)
        .and_then(|v| v.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn render_field_value(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Object(_) => adf_to_markdown(value),
        Value::Array(items) => {
            let parts: Vec<String> = items
                .iter()
                .map(render_field_value)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            parts.join("\n")
        }
        other => other.to_string(),
    }
}

fn scrub_secret_error(mut err: MaestroError, token: &str, basic_val: &str) -> MaestroError {
    if !basic_val.is_empty() {
        err.message = err.message.replace(basic_val, "***");
    }
    if !token.is_empty() {
        err.message = err.message.replace(token, "***");
    }
    err.detail = None;
    err
}

pub(crate) fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = if chunk.len() > 1 { chunk[1] } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] } else { 0 };
        let triple = ((b0 as u32) << 16) | ((b1 as u32) << 8) | (b2 as u32);

        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub(crate) fn percent_encode_query(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0F) as usize] as char);
        }
    }
    out
}
