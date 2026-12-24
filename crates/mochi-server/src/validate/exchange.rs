//! Exchange-account bodies: `OkxConnectSchema` and `ArmSchema` in
//! `packages/shared/src/schemas.ts`, and the plugin approval and catalog install, which Node
//! never had.
use std::collections::BTreeMap;

use super::*;
use mochi_domain::{default_live_limits, AccountVenue, Environment, ExchangeId, RiskSettings};
use mochi_plugin_protocol::manifest::Manifest;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

/// `secret`: `z.string().trim().min(1).max(200)`.
const SECRET: StringRule = StringRule::trimmed(200);
/// A plugin id is at most 64 characters (`mochi-plugin-host`'s `safe_id`).
const PLUGIN_ID: StringRule = StringRule {
    max: Some(64),
    ..StringRule::PLAIN
};
const PLUGIN_VERSION: StringRule = StringRule {
    max: Some(100),
    ..StringRule::PLAIN
};
const CONFIRMATION: StringRule = StringRule {
    max: Some(100),
    ..StringRule::PLAIN
};
/// An account or session id, which the server made itself.
const ID: StringRule = StringRule {
    min: Some(1),
    max: Some(100),
    ..StringRule::PLAIN
};

/// `POST /api/exchange/okx/connect`. No `Debug`, so the key cannot reach a log, and the key is
/// wiped when the connect is done.
#[derive(Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(rename_all = "camelCase")]
pub struct OkxConnectInput {
    pub api_key: String,
    pub secret_key: String,
    pub passphrase: String,
    #[zeroize(skip)]
    pub name: String,
    /// `OKX_DEMO` or `OKX_LIVE`: the schema refuses `PAPER`.
    #[zeroize(skip)]
    pub environment: AccountVenue,
    #[zeroize(skip)]
    pub limits: RiskSettings,
    #[zeroize(skip)]
    pub remember: bool,
    /// The account the owner chose to reconnect. Absent on a first connect.
    #[zeroize(skip)]
    pub account_id: Option<String>,
}

/// `POST /api/exchange/{exchange}/connect`: the plugin's credential fields by name. No `Debug`,
/// so the key cannot reach a log, and its values are wiped when the connect is done.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExchangeConnectInput {
    pub name: String,
    /// One of the exchange's own environments, e.g. `BYBIT_DEMO`.
    pub environment: AccountVenue,
    pub fields: BTreeMap<String, String>,
    pub limits: RiskSettings,
    pub remember: bool,
    /// The account the owner chose to reconnect. Absent on a first connect.
    pub account_id: Option<String>,
}

impl Drop for ExchangeConnectInput {
    fn drop(&mut self) {
        for value in self.fields.values_mut() {
            value.zeroize();
        }
    }
}

/// The body of a connect to `exchange`, whose plugin trades in `environments`. Which fields it
/// needs is the manifest's business: [`credential_refusal`] checks them once the plugin is known.
pub fn exchange_connect(
    input: Option<&Value>,
    exchange: &ExchangeId,
    environments: &[Environment],
) -> Result<ExchangeConnectInput, ApiError> {
    let options: Vec<String> = environments
        .iter()
        .map(|&environment| {
            AccountVenue::Exchange {
                exchange: exchange.clone(),
                environment,
            }
            .as_text()
        })
        .collect();
    let options: Vec<&str> = options.iter().map(String::as_str).collect();
    let checked = Fields::new(input).and_then(|mut fields| {
        fields.required("name", |v| check_string(v, &StringRule::trimmed(60)));
        fields.required("environment", |v| check_enum(v, &options));
        fields.required("fields", credential_values);
        fields.defaulted(
            "limits",
            serde_json::to_value(default_live_limits()).expect("finite default limits"),
            ai::risk,
        );
        fields.defaulted("remember", json!(false), check_bool);
        fields.optional("accountId", |v| check_string(v, &ID));
        fields.strict()
    });
    let value = checked.map_err(|issues| ApiError::bad_request(format_issues(&issues)))?;
    serde_json::from_value(value).map_err(|error| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Validated input did not fit its type: {error}"),
        )
    })
}

/// An object of credential values, each a `secret` string. Their names are checked against the
/// plugin's manifest later.
fn credential_values(input: Input) -> Checked {
    let Some(Value::Object(map)) = input else {
        return Err(vec![Issue::new(msg::invalid_type(
            "object",
            received(input),
        ))]);
    };
    let mut output = Map::new();
    let mut issues = Vec::new();
    for (name, value) in map {
        match check_string(Some(value), &SECRET) {
            Ok(value) => {
                output.insert(name.clone(), value);
            }
            Err(found) => {
                for mut issue in found {
                    issue.path.insert(0, name.clone());
                    issues.push(issue);
                }
            }
        }
    }
    if issues.is_empty() {
        Ok(Value::Object(output))
    } else {
        Err(issues)
    }
}

/// Why `fields` cannot be sent to a plugin with `manifest`: a field it asks for is missing or
/// empty, or one it does not know was given. Nothing is sent or saved short or padded.
pub fn credential_refusal(
    fields: &BTreeMap<String, Zeroizing<String>>,
    manifest: &Manifest,
) -> Option<String> {
    if let Some(field) = manifest.credential_fields.iter().find(|field| {
        fields
            .get(&field.name)
            .is_none_or(|value| js_trim(value).is_empty())
    }) {
        return Some(format!("{} is missing", field.label));
    }
    let unknown: Vec<String> = fields
        .keys()
        .filter(|name| !manifest.credential_fields.iter().any(|f| &f.name == *name))
        .cloned()
        .collect();
    (!unknown.is_empty()).then(|| format!("fields: {}", msg::unrecognized(&unknown)))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArmInput {
    pub confirmation: String,
    /// `ExchangeStatus::session_id` as the owner was shown it. Optional here only so that a
    /// request without it is told what to send: `Runtime::arm` refuses it.
    pub session_id: Option<String>,
}

/// `OkxCredentialsSchema.extend({...})`: the credentials' keys first, then the extension's.
pub(super) fn okx_connect(input: Input) -> Checked {
    let mut fields = Fields::new(input)?;
    fields.required("apiKey", |v| check_string(v, &SECRET));
    fields.required("secretKey", |v| check_string(v, &SECRET));
    fields.required("passphrase", |v| check_string(v, &SECRET));
    fields.required("name", |v| check_string(v, &StringRule::trimmed(60)));
    fields.required("environment", |v| check_enum(v, &["OKX_DEMO", "OKX_LIVE"]));
    fields.defaulted(
        "limits",
        serde_json::to_value(default_live_limits()).expect("finite default limits"),
        ai::risk,
    );
    fields.defaulted("remember", json!(false), check_bool);
    fields.optional("accountId", |v| check_string(v, &ID));
    fields.strict()
}

pub(super) fn arm(input: Input) -> Checked {
    let mut fields = Fields::new(input)?;
    fields.required("confirmation", |v| check_string(v, &CONFIRMATION));
    fields.optional("sessionId", |v| check_string(v, &ID));
    fields.strict()
}

/// `PUT /api/accounts/{id}/limits`.
#[derive(Debug, Deserialize)]
pub struct AccountLimitsInput {
    pub limits: RiskSettings,
    /// The ceilings the owner changed `limits` from, as `ExchangeStatus::limits` showed them.
    pub shown: RiskSettings,
    /// The arming phrase, needed only to let more through on an armed real account.
    pub confirmation: Option<String>,
}

pub(super) fn account_limits(input: Input) -> Checked {
    let mut fields = Fields::new(input)?;
    fields.required("limits", ai::risk);
    fields.required("shown", ai::risk);
    fields.optional("confirmation", |v| check_string(v, &CONFIRMATION));
    fields.strict()
}

/// The token a third-party upload was held under, and the typed `TRUST <KEYID>`.
#[derive(Debug, Deserialize)]
pub struct PluginApproveInput {
    pub token: String,
    pub confirmation: String,
}

pub(super) fn plugin_approve(input: Input) -> Checked {
    let mut fields = Fields::new(input)?;
    fields.required("token", |v| check_string(v, &CONFIRMATION));
    fields.required("confirmation", |v| check_string(v, &CONFIRMATION));
    fields.strict()
}

/// The plugin to install from the official catalog.
#[derive(Debug, Deserialize)]
pub struct PluginInstallInput {
    pub id: String,
    /// The version the owner agreed to; another one in the catalog is refused.
    pub version: Option<String>,
    /// The installed version the owner agreed to replace.
    pub replaces: Option<String>,
}

pub(super) fn plugin_install(input: Input) -> Checked {
    let mut fields = Fields::new(input)?;
    fields.required("id", |v| check_string(v, &PLUGIN_ID));
    fields.optional("version", |v| check_string(v, &PLUGIN_VERSION));
    fields.optional("replaces", |v| check_string(v, &PLUGIN_VERSION));
    fields.strict()
}
