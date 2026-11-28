// SPDX-License-Identifier: GPL-3.0-or-later
//! Condition Zero / CS 1.6 `BotChatter.db` loader, phrase picker and radio throttling metadata
//! (`ReGameDLL_CS` `bot/cs_bot_chatter.cpp`).
//!
//! Reads Valve's `BotChatter.db` when mounted in VFS (`BotChatter.db` / `cstrike/BotChatter.db`)
//! and one more file per voice bank a `BotProfile.db` names (`VoiceBank`), in the grammar of mp.dll's
//! `BotPhraseManager::Initialize` (`0x1001B2A0`, read 2026-11-28), and picks the sample a bot
//! says (`BotPhrase::GetSpeakable`, `0x1001ACA0`). Also holds the built-in CS 1.6 radio fallback
//! priorities and repeat cooldowns so bot teams communicate tactical events (`SpotEnemy`,
//! `BombPlanted`, `BombDefusing`, `KilledEnemy`, `PinnedDown`, `Clear`, etc.) without spamming
//! every tick.

use std::collections::HashMap;

use crate::tactics::{BotChatterEvent, RadioMessage};

/// Priority level of a `BotChatter.db` event (`BotChatterInterface`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ChatterPriority {
    Low = 0,
    Normal = 1,
    High = 2,
    Critical = 3,
}

/// Configured scheduling rules for a single [`BotChatterEvent`].
#[derive(Debug, Clone, PartialEq)]
pub struct ChatterRule {
    pub event: BotChatterEvent,
    pub priority: ChatterPriority,
    /// Minimum seconds between two broadcasts of this event by the same team.
    pub repeat_cooldown: f32,
    /// Canonical CS 1.6 radio fallback (`%!MRAD_*`).
    pub radio_fallback: RadioMessage,
    /// Optional sample phrases parsed from `BotChatter.db` (`Speak` lines).
    pub phrases: Vec<String>,
}

/// The place a phrase sample is for (`Place` inside a `BotChatter.db` block: `ANY`, `UNDEFINED`
/// or a place name).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhrasePlace {
    /// `ANY` (id `0xFFFF`): said wherever the bot is.
    Any,
    /// `UNDEFINED` (id 0): said when the bot is in no place.
    Undefined,
    /// A named place, compared without case.
    Named(String),
}

/// One sample of a [`BotPhrase`] (`BotPhrase`'s `m_voiceList` entry: file, duration, place and
/// count).
#[derive(Debug, Clone, PartialEq)]
pub struct PhraseFile {
    /// Path below `sound/` (`BaseDir` + the name the file lists).
    pub filename: String,
    /// The place the sample is for.
    pub place: PhrasePlace,
    /// `Count`: how many enemies the sample talks about (`Many` is 4); `None` is any (`0xFFFF`).
    pub count: Option<u32>,
    /// Seconds, from the WAV the first time the sample is said (`GetApproxWavePlayLen`), 1.0
    /// when the file has no length.
    duration: Option<f32>,
}

/// A named phrase of `BotChatter.db` (`Chatter <name>` block), or the callout of a place
/// (`Place <name>` block).
#[derive(Debug, Clone, PartialEq)]
pub struct BotPhrase {
    pub name: String,
    /// A `Place` block (the phrase names a place) rather than a `Chatter` one.
    pub is_place: bool,
    /// `Radio <event>` of the first (default) bank: the radio message said when no sample is.
    pub radio: Option<RadioMessage>,
    /// `Important`.
    pub important: bool,
    /// The samples of each voice bank, bank 0 being `BotChatter.db` itself.
    banks: Vec<Vec<PhraseFile>>,
    /// The index the next pick of each bank starts from (`m_nextVoiceSound`).
    next: Vec<usize>,
}

/// Why a `BotChatter.db` file stopped loading (mp.dll prints each and returns).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatterParseError {
    /// `Error parsing '%s' - expected identifier`.
    ExpectedIdentifier,
    /// `expected 'End'` / `expected Place name` / `expected Count value` / `expected radio
    /// event`: the file ended inside a block.
    UnexpectedEnd,
    /// `invalid radio event '%s'`.
    InvalidRadioEvent(String),
    /// `phrase '%s' is invalid`: a later bank names a phrase the default bank lacks.
    UnknownPhrase(String),
}

/// Parsed `BotChatter.db` ruleset and place-chatter dictionary.
#[derive(Debug, Clone)]
pub struct BotChatterDb {
    rules: HashMap<BotChatterEvent, ChatterRule>,
    places: HashMap<String, Vec<String>>,
    /// Every `Place` the database names, by lowercase name, with the spelling it gave
    /// (`BotPhraseManager::m_placeList`, whose `BotPhrase::GetName` the chat shows).
    place_names: HashMap<String, String>,
    /// Every phrase the loaded banks name, in file order.
    phrases: Vec<BotPhrase>,
}

impl Default for BotChatterDb {
    fn default() -> Self {
        Self::builtin()
    }
}

impl BotChatterDb {
    /// Built-in CS 1.6 / Condition Zero chatter priorities, cooldowns, and `%!MRAD_*` mappings.
    pub fn builtin() -> Self {
        let mut rules = HashMap::new();
        for (event, priority, repeat_cooldown, radio_fallback) in [
            (
                BotChatterEvent::SpotEnemy,
                ChatterPriority::High,
                5.0,
                RadioMessage::EnemySpotted,
            ),
            (
                BotChatterEvent::BombPlanted,
                ChatterPriority::Critical,
                6.0,
                RadioMessage::GoGoGo,
            ),
            (
                BotChatterEvent::BombDefusing,
                ChatterPriority::Critical,
                4.5,
                RadioMessage::CoverMe,
            ),
            (
                BotChatterEvent::GuardingBomb,
                ChatterPriority::Normal,
                8.0,
                RadioMessage::InPosition,
            ),
            (
                BotChatterEvent::HostageTaken,
                ChatterPriority::High,
                5.0,
                RadioMessage::FollowMe,
            ),
            (
                BotChatterEvent::VipSpotted,
                ChatterPriority::High,
                5.0,
                RadioMessage::EnemySpotted,
            ),
            (
                BotChatterEvent::HeardNoise,
                ChatterPriority::Normal,
                6.0,
                RadioMessage::NeedBackup,
            ),
            (
                BotChatterEvent::PinnedDown,
                ChatterPriority::High,
                4.5,
                RadioMessage::TakingFire,
            ),
            (
                BotChatterEvent::Blind,
                ChatterPriority::Normal,
                4.0,
                RadioMessage::TakingFire,
            ),
            (
                BotChatterEvent::KilledEnemy,
                ChatterPriority::Normal,
                3.5,
                RadioMessage::EnemyDown,
            ),
            (
                BotChatterEvent::Clear,
                ChatterPriority::Low,
                8.0,
                RadioMessage::SectorClear,
            ),
            (
                BotChatterEvent::ReportingIn,
                ChatterPriority::Low,
                6.0,
                RadioMessage::ReportingIn,
            ),
        ] {
            rules.insert(
                event,
                ChatterRule {
                    event,
                    priority,
                    repeat_cooldown,
                    radio_fallback,
                    phrases: Vec::new(),
                },
            );
        }
        Self {
            rules,
            places: HashMap::new(),
            place_names: HashMap::new(),
            phrases: Vec::new(),
        }
    }

    /// Reads the default bank, a `BotChatter.db` text, over [`Self::builtin`]; a file with an
    /// error keeps what was read before it, as mp.dll does.
    pub fn parse(input: &str) -> Self {
        let mut db = Self::builtin();
        let _ = db.load_bank(input, 0);
        db
    }

    /// `BotPhraseManager::Initialize(file, bank)` (mp.dll `0x1001B2A0`): reads a `BotChatter.db`
    /// text as voice bank `bank`. Bank 0 makes the phrases; a later bank adds its samples to
    /// the phrases that exist (`Error parsing '%s' - phrase '%s' is invalid` for one that does
    /// not). The first error ends the read and the phrases made so far stay.
    ///
    /// Grammar (tokens split by white space, `"` quotes, `//` comments): `BaseDir <dir>` sets the
    /// prefix of every sample name that follows; `Chatter <name>` or `Place <name>` opens a block
    /// of `Place <ANY|UNDEFINED|name>`, `Count <Many|n>`, `Radio <event>`, `Important` and sample
    /// names (each with the place and count set before it), closed by `End`.
    pub fn load_bank(&mut self, input: &str, bank: usize) -> Result<(), ChatterParseError> {
        let mut tokens = ChatterTokens::new(input);
        let mut base_dir = String::new();
        while let Some(token) = tokens.next() {
            if token.eq_ignore_ascii_case("BaseDir") {
                let Some(dir) = tokens.next() else {
                    return Err(ChatterParseError::ExpectedIdentifier);
                };
                base_dir = dir.chars().take(127).collect();
                continue;
            }
            let is_place = token.eq_ignore_ascii_case("Place");
            if !is_place && !token.eq_ignore_ascii_case("Chatter") {
                continue;
            }
            let Some(name) = tokens.next() else {
                return Err(ChatterParseError::ExpectedIdentifier);
            };
            let index = self.phrase_index(&name, is_place);
            let index = match (index, bank) {
                (Some(i), _) => i,
                (None, 0) => {
                    self.phrases.push(BotPhrase {
                        name: name.clone(),
                        is_place,
                        radio: None,
                        important: false,
                        banks: Vec::new(),
                        next: Vec::new(),
                    });
                    if is_place {
                        self.place_names
                            .entry(name.to_ascii_lowercase())
                            .or_insert_with(|| name.clone());
                    }
                    self.phrases.len() - 1
                }
                (None, _) => return Err(ChatterParseError::UnknownPhrase(name)),
            };
            let phrase = &mut self.phrases[index];
            if phrase.banks.len() <= bank {
                phrase.banks.resize_with(bank + 1, Vec::new);
                phrase.next.resize(bank + 1, 0);
            }
            let mut place = PhrasePlace::Any;
            let mut count: Option<u32> = None;
            let mut radio = None;
            let mut important = false;
            loop {
                let Some(item) = tokens.next() else {
                    return Err(ChatterParseError::UnexpectedEnd);
                };
                if item.eq_ignore_ascii_case("Place") {
                    let Some(p) = tokens.next() else {
                        return Err(ChatterParseError::UnexpectedEnd);
                    };
                    place = if p.eq_ignore_ascii_case("ANY") {
                        PhrasePlace::Any
                    } else if p.eq_ignore_ascii_case("UNDEFINED") {
                        PhrasePlace::Undefined
                    } else {
                        PhrasePlace::Named(p)
                    };
                } else if item.eq_ignore_ascii_case("Count") {
                    let Some(c) = tokens.next() else {
                        return Err(ChatterParseError::UnexpectedEnd);
                    };
                    count = Some(if c.eq_ignore_ascii_case("Many") {
                        4
                    } else {
                        atoi(&c)
                    });
                } else if item.eq_ignore_ascii_case("Radio") {
                    let Some(r) = tokens.next() else {
                        return Err(ChatterParseError::UnexpectedEnd);
                    };
                    radio = radio_event(&r)
                        .ok_or_else(|| ChatterParseError::InvalidRadioEvent(r.clone()))?;
                } else if item.eq_ignore_ascii_case("Important") {
                    important = true;
                } else if item.eq_ignore_ascii_case("End") {
                    break;
                } else {
                    let filename = if base_dir.is_empty() {
                        item
                    } else {
                        format!("{base_dir}{item}")
                    };
                    if phrase.is_place
                        && let PhrasePlace::Any | PhrasePlace::Undefined = place
                    {
                        self.places
                            .entry(phrase.name.to_ascii_lowercase())
                            .or_default()
                            .push(filename.clone());
                    }
                    phrase.banks[bank].push(PhraseFile {
                        filename,
                        place: place.clone(),
                        count,
                        duration: None,
                    });
                }
            }
            if bank == 0 {
                phrase.radio = radio;
                phrase.important = important;
            }
        }
        Ok(())
    }

    fn phrase_index(&self, name: &str, is_place: bool) -> Option<usize> {
        self.phrases
            .iter()
            .position(|p| p.is_place == is_place && p.name.eq_ignore_ascii_case(name))
    }

    /// The phrase called `name` (a `Chatter` block, without case), if a bank defines it.
    pub fn phrase(&self, name: &str) -> Option<&BotPhrase> {
        self.phrases
            .iter()
            .find(|p| !p.is_place && p.name.eq_ignore_ascii_case(name))
    }

    /// `BotPhrase::GetSpeakable(bank, &duration)` (mp.dll `0x1001ACA0`): the next sample of the
    /// phrase `name` in voice bank `bank` that fits where the bot is (`place`, `None` when it is
    /// in none) and how many enemies it talks about (`count`, at most 4 counts), starting from
    /// where the last pick of the bank ended and going round once. Returns the file below
    /// `sound/` and its length in seconds; `wav_ms` gives the length of the WAV at the path it
    /// is passed (`sound/<file>`) in milliseconds (`GetApproxWavePlayLen`, 0 for a file it
    /// cannot read: the original warns and takes 1 second).
    pub fn speakable(
        &mut self,
        name: &str,
        bank: usize,
        place: Option<&str>,
        count: u32,
        wav_ms: &dyn Fn(&str) -> u32,
    ) -> Option<(String, f32)> {
        let index = self
            .phrases
            .iter()
            .position(|p| !p.is_place && p.name.eq_ignore_ascii_case(name))?;
        let phrase = &mut self.phrases[index];
        let files = phrase.banks.get(bank).filter(|f| !f.is_empty())?;
        let len = files.len();
        let start = phrase.next[bank] % len;
        let wanted = count.min(4);
        for step in 0..len {
            let i = (start + step) % len;
            let file = &files[i];
            let place_ok = match &file.place {
                PhrasePlace::Any => true,
                PhrasePlace::Undefined => place.is_none(),
                PhrasePlace::Named(n) => place.is_some_and(|p| p.eq_ignore_ascii_case(n)),
            };
            if place_ok && file.count.is_none_or(|c| c == wanted) {
                phrase.next[bank] = (i + 1) % len;
                let filename = file.filename.clone();
                let cached = file.duration;
                let duration = cached.unwrap_or_else(|| {
                    let ms = wav_ms(&format!("sound/{filename}"));
                    if ms == 0 { 1.0 } else { ms as f32 / 1000.0 }
                });
                phrase.banks[bank][i].duration = Some(duration);
                return Some((filename, duration));
            }
        }
        None
    }

    /// Returns the scheduling rule for `event`.
    pub fn rule(&self, event: BotChatterEvent) -> &ChatterRule {
        &self.rules[&event]
    }

    /// The name the database gives the place `nav_place` (case-insensitive), if it names it: a
    /// place with no phrase entry has no name in chat (`BotPhraseManager::m_placeList`).
    pub fn place_phrase_name(&self, nav_place: &str) -> Option<&str> {
        self.place_names
            .get(&nav_place.to_ascii_lowercase())
            .map(String::as_str)
    }

    /// Returns parsed place-callout audio paths for `place_name`, if defined in `BotChatter.db`.
    pub fn place_samples(&self, place_name: &str) -> &[String] {
        self.places
            .get(&place_name.to_ascii_lowercase())
            .map_or(&[], Vec::as_slice)
    }

    /// Minimum team-wide cooldown before repeating `event` (or default `3.0s` for raw radio).
    pub fn team_repeat_cooldown(&self, event: Option<BotChatterEvent>) -> f32 {
        event.map_or(3.0, |e| self.rule(e).repeat_cooldown)
    }

    /// Priority of `event` (`Normal` for raw radio calls without a chatter event).
    pub fn priority(&self, event: Option<BotChatterEvent>) -> ChatterPriority {
        event.map_or(ChatterPriority::Normal, |e| self.rule(e).priority)
    }
}

/// The radio event a `Radio` line names (`EVENT_RADIO_*` of mp.dll's `GameEventType` names,
/// `0x100F7C80`): `Some(None)` for the `EVENT_START_RADIO_2` / `_3` markers, `None` for a name
/// that is no radio event.
impl RadioMessage {
    /// The retail `BotChatter.db` phrase a bot says for the reply (`Affirmative`, `Negative`,
    /// `EnemyDown`, `EnemySpotted`, `Clear`: names in mp.dll's phrase strings); the other radio
    /// messages are only said as radio.
    pub fn phrase_name(self) -> Option<&'static str> {
        Some(match self {
            Self::Affirmative => "Affirmative",
            Self::Negative => "Negative",
            Self::EnemyDown => "EnemyDown",
            Self::EnemySpotted => "EnemySpotted",
            Self::SectorClear => "Clear",
            _ => return None,
        })
    }
}

fn radio_event(name: &str) -> Option<Option<RadioMessage>> {
    let upper = name.to_ascii_uppercase();
    // Event numbers 65 to 87 are accepted (`0x1001B7D9`): `EVENT_START_RADIO_1` (64) is not.
    if matches!(
        upper.as_str(),
        "EVENT_START_RADIO_2" | "EVENT_START_RADIO_3"
    ) {
        return Some(None);
    }
    let message = match upper.strip_prefix("EVENT_RADIO_")? {
        "COVER_ME" => RadioMessage::CoverMe,
        "YOU_TAKE_THE_POINT" => RadioMessage::YouTakeThePoint,
        "HOLD_THIS_POSITION" => RadioMessage::HoldThisPosition,
        "REGROUP_TEAM" => RadioMessage::RegroupTeam,
        "FOLLOW_ME" => RadioMessage::FollowMe,
        "TAKING_FIRE" => RadioMessage::TakingFire,
        "GO_GO_GO" => RadioMessage::GoGoGo,
        "TEAM_FALL_BACK" => RadioMessage::TeamFallBack,
        "STICK_TOGETHER_TEAM" => RadioMessage::StickTogether,
        "GET_IN_POSITION_AND_WAIT" => RadioMessage::GetInPosition,
        "STORM_THE_FRONT" => RadioMessage::StormTheFront,
        "REPORT_IN_TEAM" => RadioMessage::ReportIn,
        "AFFIRMATIVE" => RadioMessage::Affirmative,
        "ENEMY_SPOTTED" => RadioMessage::EnemySpotted,
        "NEED_BACKUP" => RadioMessage::NeedBackup,
        "SECTOR_CLEAR" => RadioMessage::SectorClear,
        "IN_POSITION" => RadioMessage::InPosition,
        "REPORTING_IN" => RadioMessage::ReportingIn,
        "GET_OUT_OF_THERE" => RadioMessage::GetOutOfThere,
        "NEGATIVE" => RadioMessage::Negative,
        "ENEMY_DOWN" => RadioMessage::EnemyDown,
        _ => return None,
    };
    Some(Some(message))
}

/// `atoi`: the leading decimal digits, 0 when there are none.
fn atoi(s: &str) -> u32 {
    s.trim()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .unwrap_or(0)
}

/// The token reader of `BotChatter.db` / `BotProfile.db`: white space separates, `"..."` makes
/// one token, `//` starts a comment to the end of the line.
struct ChatterTokens<'a> {
    rest: &'a str,
}

impl<'a> ChatterTokens<'a> {
    fn new(input: &'a str) -> Self {
        Self { rest: input }
    }

    fn next(&mut self) -> Option<String> {
        loop {
            self.rest = self.rest.trim_start();
            if let Some(r) = self.rest.strip_prefix("//") {
                self.rest = r.split_once('\n').map_or("", |(_, tail)| tail);
                continue;
            }
            break;
        }
        let rest = self.rest;
        let first = rest.chars().next()?;
        if first == '"' {
            let body = &rest[1..];
            let end = body.find('"').unwrap_or(body.len());
            self.rest = body.get(end + 1..).unwrap_or("");
            return Some(body[..end].to_string());
        }
        let end = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
        let token = &rest[..end];
        self.rest = &rest[end..];
        Some(token.to_string())
    }
}

/// The length in milliseconds of a RIFF WAVE file (`GetApproxWavePlayLen`): the bytes of its
/// `data` chunk over the bytes per second of its `fmt ` chunk; 0 for anything that is not a
/// WAVE with both chunks.
pub fn wav_play_length_ms(bytes: &[u8]) -> u32 {
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return 0;
    }
    let mut pos = 12;
    let mut bytes_per_sec = 0u64;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let body = pos + 8;
        if id == b"fmt " && body + 12 <= bytes.len() {
            bytes_per_sec = u64::from(u32::from_le_bytes([
                bytes[body + 8],
                bytes[body + 9],
                bytes[body + 10],
                bytes[body + 11],
            ]));
        } else if id == b"data" {
            if bytes_per_sec == 0 {
                return 0;
            }
            // A data chunk that claims more than the file holds ends with the file.
            let len = size.min(bytes.len() - body) as u64;
            return u32::try_from(len * 1000 / bytes_per_sec).unwrap_or(u32::MAX);
        }
        pos = body + size + (size & 1);
    }
    0
}

impl BotChatterEvent {
    /// The name of the retail `BotChatter.db` phrase the event is said as. mp.dll's phrase name
    /// strings (`EnemySpotted`, `PinnedDown`, `HeardNoise`, `KilledMyEnemy`, `Clear`, `Blinded`,
    /// `HostagesTaken`) are the ones the same-named events use; the events the retail bots say
    /// under another name have none here.
    pub fn phrase_name(self) -> Option<&'static str> {
        Some(match self {
            Self::SpotEnemy => "EnemySpotted",
            Self::PinnedDown => "PinnedDown",
            Self::HeardNoise => "HeardNoise",
            Self::KilledEnemy => "KilledMyEnemy",
            Self::Clear => "Clear",
            Self::Blind => "Blinded",
            Self::HostageTaken => "HostagesTaken",
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// mp.dll `0x1001B2A0`: `BaseDir`, `Chatter` blocks with `Place`, `Count`, `Radio` and sample
    /// names; a `Place` block names a place; the builtin radio rules stay.
    #[test]
    fn gap_101_loads_the_retail_grammar_and_keeps_the_builtin_rules() {
        let sample = r#"
            // Sample BotChatter.db
            BaseDir "radio/bot/"
            Chatter EnemySpotted
                Radio EVENT_RADIO_ENEMY_SPOTTED
                Important
                Count 1
                one_a.wav
                Count Many
                Place ANY
                many_a.wav
            End
            Place BombsiteA
                bombsite_a.wav
            End
        "#;
        let db = BotChatterDb::parse(sample);
        let p = db.phrase("enemyspotted").expect("EnemySpotted");
        assert_eq!(p.radio, Some(RadioMessage::EnemySpotted));
        assert!(p.important && !p.is_place);
        assert_eq!(db.place_samples("bombsitea"), &["radio/bot/bombsite_a.wav"]);
        assert_eq!(db.place_phrase_name("BOMBSITEA"), Some("BombsiteA"));
        // Unmentioned events still keep authentic built-in rules.
        assert_eq!(
            db.rule(BotChatterEvent::BombDefusing).radio_fallback,
            RadioMessage::CoverMe
        );
    }

    /// `GetSpeakable`: samples go round in order, a sample must fit the place and the count, and
    /// its length is the WAV's (1 s when the WAV has none).
    #[test]
    fn gap_101_speakable_rotates_matches_place_and_count_and_takes_the_wav_length() {
        let sample = r#"
            BaseDir "radio/bot/"
            Chatter KilledMyEnemy
                a.wav
                b.wav
                Place Mid
                c.wav
                Place Undefined
                d.wav
            End
        "#;
        let mut db = BotChatterDb::parse(sample);
        let lengths = |path: &str| match path {
            "sound/radio/bot/a.wav" => 1500,
            "sound/radio/bot/b.wav" => 0,
            "sound/radio/bot/c.wav" => 2250,
            _ => 4000,
        };
        // At Mid: a, b, c in turn (d is for no place), then round to a.
        let pick = |db: &mut BotChatterDb, place: Option<&str>| {
            db.speakable("KilledMyEnemy", 0, place, 4, &lengths)
                .unwrap()
        };
        assert_eq!(
            pick(&mut db, Some("Mid")),
            ("radio/bot/a.wav".to_string(), 1.5)
        );
        assert_eq!(
            pick(&mut db, Some("Mid")),
            ("radio/bot/b.wav".to_string(), 1.0)
        );
        assert_eq!(
            pick(&mut db, Some("mid")),
            ("radio/bot/c.wav".to_string(), 2.25)
        );
        assert_eq!(pick(&mut db, Some("Mid")).0, "radio/bot/a.wav");
        // Nowhere in particular: the ANY samples and the UNDEFINED one.
        assert_eq!(pick(&mut db, None).0, "radio/bot/b.wav");
        assert_eq!(pick(&mut db, None).0, "radio/bot/d.wav");
        // An unknown phrase or a bank without samples says nothing.
        assert!(db.speakable("Nothing", 0, None, 4, &lengths).is_none());
        assert!(
            db.speakable("KilledMyEnemy", 1, None, 4, &lengths)
                .is_none()
        );
    }

    /// A count that does not fit, and a second bank that adds its samples to the first's phrases
    /// (an unknown phrase there is the error `phrase is invalid`).
    #[test]
    fn gap_101_counts_filter_and_banks_add_samples() {
        let mut db = BotChatterDb::parse(
            "Chatter EnemySpotted\n Count 1\n one.wav\n Count 2\n two.wav\nEnd\n",
        );
        let none = |_: &str| 0;
        assert_eq!(
            db.speakable("EnemySpotted", 0, None, 2, &none).unwrap().0,
            "two.wav"
        );
        assert_eq!(
            db.speakable("EnemySpotted", 0, None, 1, &none).unwrap().0,
            "one.wav"
        );
        assert!(db.speakable("EnemySpotted", 0, None, 3, &none).is_none());
        db.load_bank("Chatter EnemySpotted\n  Count 3\n voiceb.wav\nEnd\n", 1)
            .unwrap();
        assert_eq!(
            db.speakable("EnemySpotted", 1, None, 3, &none).unwrap().0,
            "voiceb.wav"
        );
        assert_eq!(
            db.load_bank("Chatter Mystery\n x.wav\nEnd\n", 1),
            Err(ChatterParseError::UnknownPhrase("Mystery".to_string()))
        );
    }

    /// Errors end the read and keep the earlier phrases (invalid radio event, a file that ends
    /// inside a block).
    #[test]
    fn gap_101_an_error_keeps_the_phrases_before_it() {
        let mut db = BotChatterDb::builtin();
        let err = db.load_bank(
            "Chatter Clear\n a.wav\nEnd\nChatter Help\n Radio EVENT_RADIO_NOT_A_THING\nEnd\nChatter Late\n z.wav\nEnd\n",
            0,
        );
        assert_eq!(
            err,
            Err(ChatterParseError::InvalidRadioEvent(
                "EVENT_RADIO_NOT_A_THING".to_string()
            ))
        );
        assert!(db.phrase("Clear").is_some());
        assert!(db.phrase("Late").is_none());
        let mut db = BotChatterDb::builtin();
        assert_eq!(
            db.load_bank("Chatter Clear\n a.wav\n", 0),
            Err(ChatterParseError::UnexpectedEnd)
        );
        // Radio event numbers 65 to 87 only (`0x1001B7D9`): the first start marker is outside.
        let mut db = BotChatterDb::builtin();
        assert!(
            db.load_bank("Chatter A\n Radio EVENT_START_RADIO_2\nEnd\n", 0)
                .is_ok()
        );
        assert_eq!(
            db.load_bank("Chatter B\n Radio EVENT_START_RADIO_1\nEnd\n", 0),
            Err(ChatterParseError::InvalidRadioEvent(
                "EVENT_START_RADIO_1".to_string()
            ))
        );
    }

    /// `GetApproxWavePlayLen`: data bytes over bytes per second.
    #[test]
    fn gap_101_wav_length_from_the_riff_header() {
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&0u32.to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&11025u32.to_le_bytes());
        wav.extend_from_slice(&11025u32.to_le_bytes()); // bytes per second
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&8u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&22050u32.to_le_bytes());
        wav.extend_from_slice(&vec![128u8; 22050]);
        assert_eq!(wav_play_length_ms(&wav), 2000);
        assert_eq!(wav_play_length_ms(b"not a wave file"), 0);
    }
}
