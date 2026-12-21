//! What a command can name, offered to choose from: as suggestions while typing on a platform
//! that has them, and as buttons when a command comes without what it must name.

use mochi_core::paper::PaperStore;
use mochi_plugin_protocol::integration::{
    Button, Choice, CHOICES_MAX, CHOICE_NAME_MAX, CHOICE_VALUE_MAX,
};
use mochi_store::rows;

use super::reply::Reply;
use super::words::Words;
use super::{text, Runtime};
use crate::error::ApiError;
use crate::runtime::notify_message::truncate;

/// Buttons on a card that asks which one: two rows on Discord, five on Telegram.
const PICK_MAX: usize = 10;
/// The longest button value a platform carries.
const BUTTON_VALUE_MAX: usize = 64;

/// What `option` can be, having typed `typed`, best first. `stranger` is what someone not on
/// the list may use: they are offered only what those commands name.
pub(super) fn choices(
    r: &Runtime,
    option: &str,
    typed: &str,
    stranger: Option<&[String]>,
) -> Result<Vec<Choice>, ApiError> {
    let opened = |name: &str| stranger.is_none_or(|open| open.iter().any(|o| o == name));
    let all = match option {
        "symbol" if opened("chart") || opened("chart_account") => symbols(r, stranger.is_none())?,
        "account" if opened("chart_account") || stranger.is_none() => accounts(r)?,
        "agent" if stranger.is_none() => agents(r)?,
        "signal" if stranger.is_none() => signals(r)?,
        _ => Vec::new(),
    };
    let typed = typed.trim().to_lowercase();
    Ok(all
        .into_iter()
        .filter(|choice| {
            choice.name.to_lowercase().contains(&typed)
                || choice.value.to_lowercase().contains(&typed)
        })
        .filter(|choice| !choice.value.is_empty() && choice.value.len() <= CHOICE_VALUE_MAX)
        .map(|choice| Choice {
            name: truncate(&choice.name, CHOICE_NAME_MAX),
            ..choice
        })
        .take(CHOICES_MAX)
        .collect())
}

/// A card asking which one `command` is about, with a button each; `None` for a command that
/// is not answered so, or when there is nothing to choose.
pub(super) fn picker(
    r: &Runtime,
    command: &str,
    words: &Words,
    stranger: Option<&[String]>,
) -> Result<Option<Reply>, ApiError> {
    let (title, option) = match command {
        "agent" | "pause" | "start" | "resume" | "tell" | "mode" => (words.which_agent, "agent"),
        "dismiss" | "execute" => (words.which_signal, "signal"),
        "chart" => (words.which_pair, "symbol"),
        _ => return Ok(None),
    };
    let found = choices(r, option, "", stranger)?;
    let buttons: Vec<Button> = found
        .into_iter()
        .map(|choice| Button {
            label: choice.name,
            value: format!("{command}:{}", choice.value),
        })
        .filter(|button| button.value.len() <= BUTTON_VALUE_MAX)
        .take(PICK_MAX)
        .collect();
    if buttons.is_empty() {
        return Ok(None);
    }
    let mut reply = Reply::new("👉", title);
    reply.buttons = buttons;
    reply.outcome = "asked which".into();
    Ok(Some(reply))
}

/// Every pair the chat accounts' exchanges list. For someone on the list (`listed`), symbols with
/// an open position come first, then those an agent trades; others get the pairs in the
/// exchange's order, which says nothing about the accounts.
fn symbols(r: &Runtime, listed: bool) -> Result<Vec<Choice>, ApiError> {
    let accounts = r.chat_accounts()?;
    let mut ordered: Vec<String> = Vec::new();
    let mut add = |symbol: String| {
        if !ordered.contains(&symbol) {
            ordered.push(symbol);
        }
    };
    if listed {
        for account in &accounts {
            let positions = r.engine().store().list_open_positions(&account.id);
            for position in positions.map_err(|e| r.api_error(e))? {
                add(position.symbol);
            }
        }
        let agents = rows::list_agents(r.connection()).map_err(|e| r.api_error(e))?;
        for agent in agents {
            agent.symbols.into_iter().for_each(&mut add);
        }
    }
    let mut exchanges = Vec::new();
    for account in &accounts {
        let exchange = account.market();
        if !exchanges.contains(&exchange) {
            exchanges.push(exchange);
        }
    }
    for exchange in exchanges {
        r.pair_list(&exchange).into_iter().for_each(&mut add);
    }
    Ok(ordered
        .into_iter()
        .map(|symbol| Choice {
            name: symbol.clone(),
            value: symbol,
        })
        .collect())
}

fn accounts(r: &Runtime) -> Result<Vec<Choice>, ApiError> {
    let mut accounts: Vec<Choice> = r
        .chat_accounts()?
        .into_iter()
        .map(|account| Choice {
            name: account.name,
            value: account.id,
        })
        .collect();
    accounts.sort_by_key(|choice| choice.name.to_lowercase());
    Ok(accounts)
}

fn agents(r: &Runtime) -> Result<Vec<Choice>, ApiError> {
    let agents = rows::list_agents(r.connection()).map_err(|e| r.api_error(e))?;
    let mut agents: Vec<Choice> = agents
        .into_iter()
        .map(|agent| Choice {
            name: agent.name,
            value: agent.id,
        })
        .collect();
    agents.sort_by_key(|choice| choice.name.to_lowercase());
    Ok(agents)
}

fn signals(r: &Runtime) -> Result<Vec<Choice>, ApiError> {
    let mut signals: Vec<Choice> = r
        .waiting_signals()?
        .iter()
        .map(|signal| Choice {
            name: format!(
                "{} {} · {}",
                text(&signal["decision"]["action"]),
                text(&signal["symbol"]),
                text(&signal["agentName"])
            ),
            value: text(&signal["id"]),
        })
        .collect();
    signals.sort_by_key(|choice| choice.name.to_lowercase());
    Ok(signals)
}
