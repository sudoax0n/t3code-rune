//! What each app can accept. Approval codes never go into an app link or command.

use crate::share::encode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Poke,
    Claude,
    ChatGpt,
    GrokBot,
    Muse,
    Instinct,
    OpenClaw,
    Hermes,
    Other,
}

pub const APPS: [Choice; 9] = [
    Choice::Poke,
    Choice::Claude,
    Choice::ChatGpt,
    Choice::GrokBot,
    Choice::Muse,
    Choice::Instinct,
    Choice::OpenClaw,
    Choice::Hermes,
    Choice::Other,
];

pub enum Handoff {
    Open(String),
    CopyUrl(&'static str),
    Message(&'static str, String),
    Commands(String),
    Manual,
}

impl Choice {
    pub fn name(self) -> &'static str {
        match self {
            Self::Poke => "Poke",
            Self::Claude => "Claude",
            Self::ChatGpt => "ChatGPT",
            Self::GrokBot => "Grok Bot",
            Self::Muse => "Muse",
            Self::Instinct => "Instinct",
            Self::OpenClaw => "OpenClaw",
            Self::Hermes => "Hermes Agent",
            Self::Other => "Something else…",
        }
    }

    pub fn instruction(self) -> &'static str {
        match self {
            Self::Poke => "Paste the URL and add the integration.",
            Self::Claude => {
                "In Claude, open Customize, then Connectors. Choose Add custom connector and paste the URL."
            }
            Self::ChatGpt => {
                "Open chatgpt.com/plugins on the web, then + and Add custom MCP server. Paste the URL. Choose OAuth."
            }
            Self::GrokBot => "Send this message to any of your Grok Bots.",
            Self::Muse => "Send this message to Muse.",
            Self::Instinct => {
                "In Instinct, open Settings, then MCP connections, if your account has it."
            }
            Self::OpenClaw => "Run these commands where OpenClaw runs.",
            Self::Hermes => "On a remote host, paste the final URL back when asked.",
            Self::Other => "Add a remote MCP server with OAuth.",
        }
    }

    pub fn handoff(self, url: &str) -> Handoff {
        match self {
            Self::Poke => Handoff::Open(format!(
                "https://poke.com/integrations/new?name=T3%20Code&url={}",
                encode(url)
            )),
            Self::Claude => Handoff::Open(format!(
                "https://claude.ai/customize/connectors?modal=add-custom-connector&connectorName=T3%20Code&connectorUrl={}",
                encode(url)
            )),
            Self::ChatGpt => Handoff::CopyUrl("https://chatgpt.com/plugins"),
            Self::GrokBot => Handoff::Message(
                "https://x.ai/bot",
                format!("Add the MCP server {url} and connect it."),
            ),
            Self::Muse => Handoff::Message(
                "https://muse.ai",
                format!("Create a custom connector for the MCP server {url}."),
            ),
            Self::Instinct => Handoff::Message(
                "https://app.instinct.com",
                format!("Connect the MCP server {url}."),
            ),
            Self::OpenClaw => Handoff::Commands(format!(
                "openclaw gateway stop\nopenclaw mcp add t3code --url {url} --transport streamable-http --auth oauth\nopenclaw mcp login t3code\nopenclaw gateway start"
            )),
            Self::Hermes => Handoff::Commands(format!(
                "hermes mcp add t3code --url {url} --auth oauth --connect-timeout 315"
            )),
            Self::Other => Handoff::Manual,
        }
    }
}

/// Only a bare DNS name is safe to paste into the shell commands.
pub fn tunnel_url(host: &str) -> Option<String> {
    let valid = |label: &str| {
        !label.is_empty() && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    (host.contains('.') && host.split('.').all(valid)).then(|| format!("https://{host}/mcp"))
}

#[test]
fn only_tunnel_hosts_reach_commands_and_the_app_gets_an_encoded_url() {
    for bad in
        ["localhost", "https://a.b", "a.b;echo", "a.b/path", "a.b?token=secret", "a..b", "a.b\n"]
    {
        assert!(tunnel_url(bad).is_none());
    }
    let url = tunnel_url("dev-1.example.org").unwrap();
    let Handoff::Open(link) = Choice::Claude.handoff(&url) else { panic!() };
    assert!(link.ends_with("connectorUrl=https%3A%2F%2Fdev-1.example.org%2Fmcp"));
    let Handoff::Commands(commands) = Choice::OpenClaw.handoff(&url) else { panic!() };
    assert!(commands.contains("--url https://dev-1.example.org/mcp --transport streamable-http"));
}
