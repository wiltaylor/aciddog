use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    Pair {
        token: String,
        name: String,
        platform: String,
    },
    Connect {
        name: String,
        platform: String,
        version: u32,
        #[serde(default)]
        elevation_helper: bool,
    },
    Accepted,
    Error {
        message: String,
    },
    Open {
        shell: String,
        cols: u16,
        rows: u16,
        elevated: bool,
    },
    Input {
        shell: String,
        data: Vec<u8>,
    },
    Resize {
        shell: String,
        cols: u16,
        rows: u16,
    },
    Close {
        shell: String,
    },
    Output {
        shell: String,
        data: Vec<u8>,
    },
    Exit {
        shell: String,
        code: Option<i32>,
    },
    Ping,
    Pong,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairCode {
    pub url: String,
    pub public_key: String,
    pub token: String,
    pub expires_at: i64,
}

pub const NOISE: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";
