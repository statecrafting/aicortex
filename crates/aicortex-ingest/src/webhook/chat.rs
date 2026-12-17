//! Slack slash commands and explicit message shortcuts only (032 D-3, D-5).

use super::{Ack, Capture, Failure, Webhooks, capture, malformed, source, verify};
use aicortex_api::Api;
use aicortex_store::WebhookRepo;
use axum::extract::Request;
use serde::Deserialize;

#[derive(Deserialize)]
struct External {
    id: String,
}
#[derive(Deserialize)]
struct Identity {
    team: External,
    user: External,
}
#[derive(Deserialize)]
struct Message {
    text: String,
    user: Option<String>,
    // A bot's message names no user, only its bot (B-4: anyone else).
    bot_id: Option<String>,
    ts: Option<String>,
}
#[derive(Deserialize)]
struct Shortcut {
    #[serde(rename = "type")]
    kind: String,
    message: Message,
    channel: Option<External>,
}

pub(super) async fn receive(
    webhooks: &Webhooks,
    api: &Api,
    request: Request,
) -> Result<Ack, Failure> {
    // D-5: the declared length, then the endpoint budget, then the body.
    let (parts, body) = request.into_parts();
    verify::ceiling(&parts.headers)?;
    let now = webhooks.now();
    webhooks
        .budget
        .take("slack:endpoint".into(), 600, now.get())?;
    let headers = parts.headers;
    let bytes = verify::read(body).await?;
    let key = webhooks.slack_key(api).await?;
    if !verify::signature(&headers, &bytes, key.as_bytes(), false, now.get()) {
        return Err(webhooks.budget.invalid());
    }
    let form = std::str::from_utf8(&bytes).map_err(|_| malformed())?;
    let payload = field(form, "payload")?;
    // Deserialize identity alone. Serde skips message content until after the binding budget (D-5).
    let (team, user) = if let Some(payload) = &payload {
        let identity: Identity = serde_json::from_str(payload).map_err(|_| malformed())?;
        (identity.team.id, identity.user.id)
    } else {
        (required(form, "team_id")?, required(form, "user_id")?)
    };
    if team.is_empty() || user.is_empty() || team.len() > 256 || user.len() > 256 {
        return Err(malformed());
    }
    webhooks
        .budget
        .take(format!("slack:workspace:{team}"), 120, now.get())?;
    webhooks.budget.take(
        format!("slack:identity:{}", serde_json::json!([team, user])),
        30,
        now.get(),
    )?;
    let binding = WebhookRepo::identity(api.app.store(), &team, &user).await?;
    let (text, author, channel, timestamp) = if let Some(payload) = payload {
        let shortcut: Shortcut = serde_json::from_str(&payload).map_err(|_| malformed())?;
        if shortcut.kind != "message_action" {
            return Err(malformed());
        }
        let author = match (shortcut.message.user, shortcut.message.bot_id) {
            (Some(user), _) => user,
            (None, Some(bot)) => format!("bot:{bot}"),
            (None, None) => return Err(malformed()),
        };
        (
            shortcut.message.text,
            author,
            shortcut.channel.map(|c| c.id),
            shortcut.message.ts,
        )
    } else {
        if required(form, "command")? != "/aicortex" {
            return Err(malformed());
        }
        let text = required(form, "text")?;
        if let Some(code) = text.strip_prefix("link ") {
            WebhookRepo::link(api.app.store(), code.trim(), &team, &user, now)
                .await
                .map_err(|_| malformed())?;
            webhooks.attach_pending(api, &team, &user).await?;
            return Ok(Ack::state("linked"));
        }
        (
            text,
            user.clone(),
            field(form, "channel_id")?,
            field(form, "trigger_id")?,
        )
    };
    let Some(binding) = binding else {
        if !WebhookRepo::unbound(api.app.store(), &team, &user).await? {
            webhooks.count_pending(&team, &user).await?;
        }
        return Ok(Ack::state("unbound"));
    };
    let own = author == binding.external_user;
    let actor = if own {
        binding.scope.owner.as_str().to_owned()
    } else {
        format!("slack:{team}:{author}")
    };
    let source = source(
        "slack",
        serde_json::json!({"team":team,"user":user,"author":author,
        "channel":channel,"message_ts":timestamp,"kind":if own { "assertion" } else { "public" }}),
    )?;
    capture(
        api,
        Capture {
            scope: binding.scope.clone(),
            text,
            source,
            actor,
            own,
            captured: now,
        },
        Some(&binding),
        now,
    )
    .await
}

fn required(form: &str, name: &str) -> Result<String, Failure> {
    field(form, name)?.ok_or_else(malformed)
}

fn field(form: &str, name: &str) -> Result<Option<String>, Failure> {
    let mut found = None;
    for pair in form.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if decode(key)? == name {
            if found.is_some() {
                return Err(malformed());
            }
            found = Some(decode(value)?);
        }
    }
    Ok(found)
}

fn decode(text: &str) -> Result<String, Failure> {
    let mut decoded = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        decoded.push(match byte {
            b'+' => b' ',
            b'%' => {
                let hi = char::from(bytes.next().ok_or_else(malformed)?)
                    .to_digit(16)
                    .ok_or_else(malformed)?;
                let lo = char::from(bytes.next().ok_or_else(malformed)?)
                    .to_digit(16)
                    .ok_or_else(malformed)?;
                u8::try_from(hi * 16 + lo).map_err(|_| malformed())?
            }
            value => value,
        });
    }
    String::from_utf8(decoded).map_err(|_| malformed())
}
