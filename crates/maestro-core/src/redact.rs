use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RedactedArgv(Vec<String>);

impl RedactedArgv {
    pub fn new(argv: &[String], prompt_index: Option<usize>, stdin_prompt: Option<&str>) -> Self {
        let mut out = argv.to_vec();
        if let Some(slot) = prompt_index.and_then(|idx| out.get_mut(idx)) {
            let hash = sha256_hex(slot);
            *slot = format!("<prompt sha256:{hash}>");
        }
        if let Some(prompt) = stdin_prompt {
            let hash = sha256_hex(prompt);
            out.push(format!("<prompt sha256:{hash}>"));
        }
        Self(out)
    }

    pub fn as_slice(&self) -> &[String] {
        &self.0
    }

    pub fn into_vec(self) -> Vec<String> {
        self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
