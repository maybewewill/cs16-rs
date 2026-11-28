//! On-disk formats of the retail Server Browser, byte-for-byte as Build 10210 writes them.
//!
//! Retail `ServerBrowser.dll` keeps two files (verified against `ServerBrowser.dll` imports and
//! strings, and a Steam-written copy of each):
//!
//! * `platform/config/ServerBrowser.vdf` (`CServerBrowserDialog::SaveUserConfig`): root `"Filters"`
//!   holding only `"gamelist"` (the active tab: `internet|favorites|history|spectate|lan|friends`)
//!   and a `"Filters"` block with one block per page (`InternetGames`, `FavoriteGames`,
//!   `HistoryGames`, `SpectateGames`, `LanGames`, `FriendsGames`), each with `ping`, `NoFull`,
//!   `NoEmpty`, `NoPassword`, `ValidSteamAccount`, `secure`. It never holds server lists.
//! * Favourites and history are not stored by the DLL at all: it only calls Steam's
//!   `ISteamMatchmaking` (`FavoritesListChanged_t`, `AddFavoriteGame`). The Steam client persists
//!   them in `userdata/<accountid>/7/remote/serverbrowser_hist.vdf`: root `"Filters"` with
//!   `"favorites"` and `"history"` blocks of numbered entries (`name`, `address`, `LastPlayed`,
//!   `appid`, `accountid`). We emulate that exact file and layout inside our own install
//!   (`userdata/0/7/remote/`), with no Steam dependency.

/// A KeyValues node: `"key" "value"` or `"key" { children }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kv {
    pub key: String,
    pub value: KvValue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KvValue {
    Str(String),
    Block(Vec<Kv>),
}

impl Kv {
    pub fn string(key: &str, value: &str) -> Self {
        Self {
            key: key.to_string(),
            value: KvValue::Str(value.to_string()),
        }
    }

    pub fn block(key: &str, children: Vec<Kv>) -> Self {
        Self {
            key: key.to_string(),
            value: KvValue::Block(children),
        }
    }

    pub fn children(&self) -> &[Kv] {
        match &self.value {
            KvValue::Block(c) => c,
            KvValue::Str(_) => &[],
        }
    }

    pub fn children_mut(&mut self) -> Option<&mut Vec<Kv>> {
        match &mut self.value {
            KvValue::Block(c) => Some(c),
            KvValue::Str(_) => None,
        }
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.children()
            .iter()
            .find(|c| c.key.eq_ignore_ascii_case(key))
            .and_then(|c| match &c.value {
                KvValue::Str(s) => Some(s.as_str()),
                KvValue::Block(_) => None,
            })
    }

    pub fn get_block(&self, key: &str) -> Option<&Kv> {
        self.children()
            .iter()
            .find(|c| c.key.eq_ignore_ascii_case(key) && matches!(c.value, KvValue::Block(_)))
    }

    /// Sets (or appends) a string child, keeping the position of an existing key.
    pub fn set_str(&mut self, key: &str, value: &str) {
        let Some(children) = self.children_mut() else {
            return;
        };
        if let Some(c) = children
            .iter_mut()
            .find(|c| c.key.eq_ignore_ascii_case(key))
        {
            c.value = KvValue::Str(value.to_string());
        } else {
            children.push(Kv::string(key, value));
        }
    }

    fn write(&self, depth: usize, out: &mut String) {
        let pad = "\t".repeat(depth);
        match &self.value {
            KvValue::Str(v) => {
                out.push_str(&format!("{pad}\"{}\"\t\t\"{}\"\n", self.key, v));
            }
            KvValue::Block(children) => {
                out.push_str(&format!("{pad}\"{}\"\n{pad}{{\n", self.key));
                for c in children {
                    c.write(depth + 1, out);
                }
                out.push_str(&format!("{pad}}}\n"));
            }
        }
    }

    /// Serialises in the Source KeyValues text layout (tabs, `"key"\t\t"value"`).
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        self.write(0, &mut out);
        out
    }

    /// Parses the first top-level block of a KeyValues text; `None` when malformed.
    pub fn parse(text: &str) -> Option<Kv> {
        let mut toks = Tokens::new(text);
        let key = toks.next_string()?;
        parse_pair(key, &mut toks)
    }
}

struct Tokens<'a> {
    chars: std::iter::Peekable<std::str::Chars<'a>>,
}

enum Tok {
    Str(String),
    Open,
    Close,
}

impl<'a> Tokens<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            chars: text.chars().peekable(),
        }
    }

    fn next_tok(&mut self) -> Option<Tok> {
        loop {
            let c = *self.chars.peek()?;
            if c.is_whitespace() {
                self.chars.next();
            } else if c == '/' {
                // `//` comments
                self.chars.next();
                if self.chars.peek() == Some(&'/') {
                    for ch in self.chars.by_ref() {
                        if ch == '\n' {
                            break;
                        }
                    }
                }
            } else {
                break;
            }
        }
        match self.chars.next()? {
            '{' => Some(Tok::Open),
            '}' => Some(Tok::Close),
            '"' => {
                let mut s = String::new();
                for ch in self.chars.by_ref() {
                    if ch == '"' {
                        break;
                    }
                    s.push(ch);
                }
                Some(Tok::Str(s))
            }
            other => {
                let mut s = String::from(other);
                while let Some(&c) = self.chars.peek() {
                    if c.is_whitespace() || c == '{' || c == '}' || c == '"' {
                        break;
                    }
                    s.push(c);
                    self.chars.next();
                }
                Some(Tok::Str(s))
            }
        }
    }

    fn next_string(&mut self) -> Option<String> {
        match self.next_tok()? {
            Tok::Str(s) => Some(s),
            _ => None,
        }
    }
}

/// Parses the value of `key` (string or `{...}` block) from the token stream.
fn parse_pair(key: String, toks: &mut Tokens<'_>) -> Option<Kv> {
    match toks.next_tok()? {
        Tok::Str(v) => Some(Kv {
            key,
            value: KvValue::Str(v),
        }),
        Tok::Open => {
            let mut inner = Vec::new();
            loop {
                match toks.next_tok()? {
                    Tok::Close => break,
                    Tok::Open => return None,
                    Tok::Str(k2) => inner.push(parse_pair(k2, toks)?),
                }
            }
            Some(Kv {
                key,
                value: KvValue::Block(inner),
            })
        }
        Tok::Close => None,
    }
}

/// The page names `ServerBrowser.vdf` keys its per-page filter blocks by, in file order.
pub const FILTER_PAGES: [(&str, &str); 6] = [
    ("internet", "InternetGames"),
    ("favorites", "FavoriteGames"),
    ("history", "HistoryGames"),
    ("spectate", "SpectateGames"),
    ("lan", "LanGames"),
    ("friends", "FriendsGames"),
];

/// The six per-page filter keys retail stores, with their default `"0"`.
pub const FILTER_KEYS: [&str; 6] = [
    "ping",
    "NoFull",
    "NoEmpty",
    "NoPassword",
    "ValidSteamAccount",
    "secure",
];

/// The retail first-run `ServerBrowser.vdf` (all filters off, Internet tab).
pub fn default_server_browser_config() -> Kv {
    let page = || Kv::block("", FILTER_KEYS.iter().map(|k| Kv::string(k, "0")).collect());
    let blocks = FILTER_PAGES
        .iter()
        .map(|(_, name)| Kv {
            key: (*name).to_string(),
            ..page()
        })
        .collect();
    Kv::block(
        "Filters",
        vec![
            Kv::string("gamelist", "internet"),
            Kv::block("Filters", blocks),
        ],
    )
}

/// One `serverbrowser_hist.vdf` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredServer {
    pub name: String,
    pub address: String,
    pub last_played: u64,
}

/// `serverbrowser_hist.vdf`: favourites and history, exactly as the Steam client writes them.
pub fn serialize_server_lists(favorites: &[StoredServer], history: &[StoredServer]) -> String {
    let list = |name: &str, entries: &[StoredServer]| {
        Kv::block(
            name,
            entries
                .iter()
                .enumerate()
                .map(|(i, e)| {
                    Kv::block(
                        &(i + 1).to_string(),
                        vec![
                            Kv::string("name", &e.name),
                            Kv::string("address", &e.address),
                            Kv::string("LastPlayed", &e.last_played.to_string()),
                            Kv::string("appid", "0"),
                            Kv::string("accountid", "0"),
                        ],
                    )
                })
                .collect(),
        )
    };
    Kv::block(
        "Filters",
        vec![list("favorites", favorites), list("history", history)],
    )
    .to_text()
}

/// Parses `serverbrowser_hist.vdf` into `(favorites, history)`.
pub fn parse_server_lists(text: &str) -> (Vec<StoredServer>, Vec<StoredServer>) {
    let Some(root) = Kv::parse(text) else {
        return (Vec::new(), Vec::new());
    };
    let read = |name: &str| -> Vec<StoredServer> {
        let Some(block) = root.get_block(name) else {
            return Vec::new();
        };
        let mut entries: Vec<(u32, StoredServer)> = block
            .children()
            .iter()
            .filter_map(|c| {
                let idx = c.key.parse::<u32>().ok()?;
                let address = c.get_str("address")?.to_string();
                Some((
                    idx,
                    StoredServer {
                        name: c.get_str("name").unwrap_or(&address).to_string(),
                        address,
                        last_played: c
                            .get_str("LastPlayed")
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(0),
                    },
                ))
            })
            .collect();
        entries.sort_by_key(|(i, _)| *i);
        entries.into_iter().map(|(_, s)| s).collect()
    };
    (read("favorites"), read("history"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RETAIL_SAMPLE: &str = "\"Filters\"\n{\n\t\"favorites\"\n\t{\n\t\t\"1\"\n\t\t{\n\t\t\t\"name\"\t\t\"45.10.41.206:27015\"\n\t\t\t\"address\"\t\t\"45.10.41.206:27015\"\n\t\t\t\"LastPlayed\"\t\t\"1760801483\"\n\t\t\t\"appid\"\t\t\"0\"\n\t\t\t\"accountid\"\t\t\"0\"\n\t\t}\n\t}\n\t\"history\"\n\t{\n\t\t\"1\"\n\t\t{\n\t\t\t\"name\"\t\t\"45.10.41.206:27015\"\n\t\t\t\"address\"\t\t\"45.10.41.206:27015\"\n\t\t\t\"LastPlayed\"\t\t\"1760801483\"\n\t\t\t\"appid\"\t\t\"0\"\n\t\t\t\"accountid\"\t\t\"0\"\n\t\t}\n\t\t\"2\"\n\t\t{\n\t\t\t\"name\"\t\t\"192.168.100.3:27015\"\n\t\t\t\"address\"\t\t\"192.168.100.3:27015\"\n\t\t\t\"LastPlayed\"\t\t\"1772626135\"\n\t\t\t\"appid\"\t\t\"0\"\n\t\t\t\"accountid\"\t\t\"0\"\n\t\t}\n\t}\n}\n";

    #[test]
    fn gap_170_server_lists_file_matches_steam_serverbrowser_hist_vdf_byte_for_byte() {
        let (fav, hist) = parse_server_lists(RETAIL_SAMPLE);
        assert_eq!(fav.len(), 1);
        assert_eq!(hist.len(), 2);
        assert_eq!(hist[1].address, "192.168.100.3:27015");
        assert_eq!(hist[1].last_played, 1_772_626_135);
        // Re-serialising the parsed retail file reproduces it exactly.
        assert_eq!(serialize_server_lists(&fav, &hist), RETAIL_SAMPLE);
    }

    #[test]
    fn gap_170_default_server_browser_config_is_exactly_retail() {
        let text = default_server_browser_config().to_text();
        let parsed = Kv::parse(&text).expect("round-trip parse");
        assert_eq!(parsed, default_server_browser_config());
        assert_eq!(parsed.key, "Filters");
        assert_eq!(parsed.get_str("gamelist"), Some("internet"));
        let filters = parsed.get_block("Filters").expect("Filters block");
        let names: Vec<&str> = filters.children().iter().map(|c| c.key.as_str()).collect();
        assert_eq!(
            names,
            [
                "InternetGames",
                "FavoriteGames",
                "HistoryGames",
                "SpectateGames",
                "LanGames",
                "FriendsGames"
            ]
        );
        for page in filters.children() {
            let keys: Vec<&str> = page.children().iter().map(|c| c.key.as_str()).collect();
            assert_eq!(keys, FILTER_KEYS, "page {}", page.key);
        }
        // Only gamelist + Filters at the root: no server lists in this file.
        assert_eq!(parsed.children().len(), 2);
    }
}
