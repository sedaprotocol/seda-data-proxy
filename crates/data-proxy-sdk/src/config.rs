use std::fmt;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Environment {
    Mainnet,
    Testnet,
    Devnet,
}

impl Environment {
    pub const ALL: [Environment; 3] = [Environment::Mainnet, Environment::Testnet, Environment::Devnet];

    pub fn as_str(&self) -> &'static str {
        match self {
            Environment::Mainnet => "mainnet",
            Environment::Testnet => "testnet",
            Environment::Devnet => "devnet",
        }
    }

    /// Exact (case-sensitive) match on the enum value, like `Object.values(Environment).includes(value)`.
    pub fn parse(value: &str) -> Option<Environment> {
        match value {
            "mainnet" => Some(Environment::Mainnet),
            "testnet" => Some(Environment::Testnet),
            "devnet" => Some(Environment::Devnet),
            _ => None,
        }
    }
}

impl fmt::Display for Environment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Environment {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Environment::parse(s).ok_or(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DataProxyOptions {
    pub chain_id: Option<String>,
    pub rpc_url: String,

    pub fast_allowed_clients: Vec<String>,
    /// JS `number`.
    pub fast_max_proof_age_ms: f64,

    /// URL to the explorer page
    pub explorer_url: String,

    pub private_key: Vec<u8>,

    pub core_contract: Option<String>,
}

/// `Partial<DataProxyOptions>`: `None` fields don't override the defaults.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DataProxyOptionsOverride {
    pub chain_id: Option<String>,
    pub rpc_url: Option<String>,
    pub fast_allowed_clients: Option<Vec<String>>,
    pub fast_max_proof_age_ms: Option<f64>,
    pub explorer_url: Option<String>,
    pub private_key: Option<Vec<u8>>,
    pub core_contract: Option<String>,
}

const DEFAULT_FAST_MAX_PROOF_AGE_MS: f64 = 1000.0 * 60.0 * 5.0; // 5 minutes

pub fn default_config(environment: Environment) -> DataProxyOptions {
    let (chain_id, rpc_url, explorer_url) = match environment {
        Environment::Mainnet => ("seda-1", "https://rpc.seda.xyz", "https://explorer.seda.xyz"),
        Environment::Testnet => (
            "seda-1-testnet",
            "https://rpc.testnet.seda.xyz",
            "https://testnet.explorer.seda.xyz",
        ),
        Environment::Devnet => (
            "seda-1-devnet",
            "https://rpc.devnet.seda.xyz",
            "https://devnet.test.explorer.seda.xyz",
        ),
    };

    DataProxyOptions {
        chain_id: Some(chain_id.to_string()),
        rpc_url: rpc_url.to_string(),
        explorer_url: explorer_url.to_string(),
        private_key: Vec::new(),
        fast_max_proof_age_ms: DEFAULT_FAST_MAX_PROOF_AGE_MS,
        fast_allowed_clients: Vec::new(),
        core_contract: None,
    }
}

/// Base config used when no environment is given.
pub(crate) fn base_config_without_environment() -> DataProxyOptions {
    DataProxyOptions {
        chain_id: None,
        rpc_url: String::new(),
        explorer_url: String::new(),
        private_key: Vec::new(),
        fast_max_proof_age_ms: DEFAULT_FAST_MAX_PROOF_AGE_MS,
        fast_allowed_clients: Vec::new(),
        core_contract: None,
    }
}

impl DataProxyOptions {
    /// `{ ...self, ...overrides }` with undefined override keys removed.
    pub fn merged(mut self, overrides: DataProxyOptionsOverride) -> Self {
        if let Some(v) = overrides.chain_id {
            self.chain_id = Some(v);
        }
        if let Some(v) = overrides.rpc_url {
            self.rpc_url = v;
        }
        if let Some(v) = overrides.fast_allowed_clients {
            self.fast_allowed_clients = v;
        }
        if let Some(v) = overrides.fast_max_proof_age_ms {
            self.fast_max_proof_age_ms = v;
        }
        if let Some(v) = overrides.explorer_url {
            self.explorer_url = v;
        }
        if let Some(v) = overrides.private_key {
            self.private_key = v;
        }
        if let Some(v) = overrides.core_contract {
            self.core_contract = Some(v);
        }
        self
    }
}
