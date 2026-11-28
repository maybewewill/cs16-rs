//! Zero-dependency RFC 8259 JSON encoder/decoder for the Python `json` module.

use crate::value::{Heap, HeapObj, PyKey, PyVal};
use crate::vm::{MAX_SEQ_LEN, MAX_STR_LEN};

const MAX_JSON_DEPTH: usize = 32;

fn push_checked(out: &mut String, s: &str) -> Result<(), String> {
    if out.len().saturating_add(s.len()) > MAX_STR_LEN {
        return Err("MemoryError: JSON output exceeds maximum string length".to_string());
    }
    out.push_str(s);
    Ok(())
}

fn push_char_checked(out: &mut String, ch: char) -> Result<(), String> {
    if out.len().saturating_add(ch.len_utf8()) > MAX_STR_LEN {
        return Err("MemoryError: JSON output exceeds maximum string length".to_string());
    }
    out.push(ch);
    Ok(())
}

fn push_spaces_checked(out: &mut String, spaces: usize) -> Result<(), String> {
    if out.len().saturating_add(spaces) > MAX_STR_LEN {
        return Err("MemoryError: JSON output exceeds maximum string length".to_string());
    }
    for _ in 0..spaces {
        out.push(' ');
    }
    Ok(())
}

/// Serializes a [`PyVal`] into a JSON string (`json.dumps`).
pub fn json_dumps(
    heap: &Heap,
    val: &PyVal,
    indent: Option<usize>,
    sort_keys: bool,
) -> Result<String, String> {
    let mut out = String::new();
    encode_val(heap, val, indent, sort_keys, 0, &mut out)?;
    Ok(out)
}

fn encode_val(
    heap: &Heap,
    val: &PyVal,
    indent: Option<usize>,
    sort_keys: bool,
    depth: usize,
    out: &mut String,
) -> Result<(), String> {
    if depth > MAX_JSON_DEPTH {
        return Err("Circular reference or max nesting depth exceeded in JSON".to_string());
    }
    match val {
        PyVal::None => push_checked(out, "null")?,
        PyVal::Bool(b) => push_checked(out, if *b { "true" } else { "false" })?,
        PyVal::Int(n) => push_checked(out, &n.to_string())?,
        PyVal::Float(f) => {
            if !f.is_finite() {
                return Err("Out of range float values are not JSON compliant".to_string());
            }
            let s = format!("{f}");
            push_checked(out, &s)?;
            if !s.contains('.') && !s.contains('e') && !s.contains('E') {
                push_checked(out, ".0")?;
            }
        }
        PyVal::Str(s) => encode_str(s, out)?,
        PyVal::Tuple(items) => {
            encode_seq(heap, items, indent, sort_keys, depth, out)?;
        }
        PyVal::Handle(id) => match heap.get(*id) {
            Some(HeapObj::List(items)) => {
                encode_seq(heap, items, indent, sort_keys, depth, out)?;
            }
            Some(HeapObj::Dict(entries)) => {
                encode_dict(heap, entries, indent, sort_keys, depth, out)?;
            }
            _ => {
                return Err("Object is not JSON serializable".to_string());
            }
        },
    }
    Ok(())
}

fn encode_str(s: &str, out: &mut String) -> Result<(), String> {
    push_char_checked(out, '"')?;
    for ch in s.chars() {
        match ch {
            '"' => push_checked(out, "\\\"")?,
            '\\' => push_checked(out, "\\\\")?,
            '\n' => push_checked(out, "\\n")?,
            '\r' => push_checked(out, "\\r")?,
            '\t' => push_checked(out, "\\t")?,
            '\x08' => push_checked(out, "\\b")?,
            '\x0C' => push_checked(out, "\\f")?,
            c if (c as u32) < 0x20 => {
                push_checked(out, &format!("\\u{:04x}", c as u32))?;
            }
            c => push_char_checked(out, c)?,
        }
    }
    push_char_checked(out, '"')?;
    Ok(())
}

fn encode_seq(
    heap: &Heap,
    items: &[PyVal],
    indent: Option<usize>,
    sort_keys: bool,
    depth: usize,
    out: &mut String,
) -> Result<(), String> {
    push_char_checked(out, '[')?;
    if !items.is_empty() {
        for (idx, it) in items.iter().enumerate() {
            if idx > 0 {
                push_char_checked(out, ',')?;
            }
            if let Some(ind) = indent {
                push_char_checked(out, '\n')?;
                push_spaces_checked(out, (depth + 1).saturating_mul(ind))?;
            } else if idx > 0 {
                push_char_checked(out, ' ')?;
            }
            encode_val(heap, it, indent, sort_keys, depth + 1, out)?;
        }
        if let Some(ind) = indent {
            push_char_checked(out, '\n')?;
            push_spaces_checked(out, depth.saturating_mul(ind))?;
        }
    }
    push_char_checked(out, ']')?;
    Ok(())
}

fn encode_dict(
    heap: &Heap,
    entries: &[(PyKey, PyVal)],
    indent: Option<usize>,
    sort_keys: bool,
    depth: usize,
    out: &mut String,
) -> Result<(), String> {
    let mut pairs: Vec<(String, &PyVal)> = Vec::with_capacity(entries.len());
    for (k, v) in entries {
        let ks = match k {
            PyKey::Str(s) => s.clone(),
            PyKey::Int(n) => n.to_string(),
            PyKey::None => "null".to_string(),
            PyKey::FloatBits(b) => f64::from_bits(*b).to_string(),
            PyKey::Tuple(_) => return Err("keys must be str, int, float, bool or None".to_string()),
        };
        pairs.push((ks, v));
    }
    if sort_keys {
        pairs.sort_by(|a, b| a.0.cmp(&b.0));
    }
    push_char_checked(out, '{')?;
    if !pairs.is_empty() {
        for (idx, (k, v)) in pairs.iter().enumerate() {
            if idx > 0 {
                push_char_checked(out, ',')?;
            }
            if let Some(ind) = indent {
                push_char_checked(out, '\n')?;
                push_spaces_checked(out, (depth + 1).saturating_mul(ind))?;
            } else if idx > 0 {
                push_char_checked(out, ' ')?;
            }
            encode_str(k, out)?;
            push_checked(out, ": ")?;
            encode_val(heap, v, indent, sort_keys, depth + 1, out)?;
        }
        if let Some(ind) = indent {
            push_char_checked(out, '\n')?;
            push_spaces_checked(out, depth.saturating_mul(ind))?;
        }
    }
    push_char_checked(out, '}')?;
    Ok(())
}

/// Parses a JSON string into a [`PyVal`] (`json.loads`).
pub fn json_loads(heap: &mut Heap, src: &str) -> Result<PyVal, String> {
    let mut parser = JsonParser {
        chars: src.chars().collect(),
        pos: 0,
    };
    parser.skip_ws();
    let val = parser.parse_value(heap, 0)?;
    parser.skip_ws();
    if parser.pos < parser.chars.len() {
        return Err("Extra data after JSON value".to_string());
    }
    Ok(val)
}

struct JsonParser {
    chars: Vec<char>,
    pos: usize,
}

impl JsonParser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        Some(c)
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t' | '\n' | '\r')) {
            self.pos += 1;
        }
    }

    fn parse_value(&mut self, heap: &mut Heap, depth: usize) -> Result<PyVal, String> {
        if depth > MAX_JSON_DEPTH {
            return Err("JSON nesting depth exceeded".to_string());
        }
        self.skip_ws();
        match self.peek() {
            Some('n') => self.expect_lit("null").map(|()| PyVal::None),
            Some('t') => self.expect_lit("true").map(|()| PyVal::Bool(true)),
            Some('f') => self.expect_lit("false").map(|()| PyVal::Bool(false)),
            Some('"') => self.parse_string().map(PyVal::Str),
            Some('[') => self.parse_array(heap, depth + 1),
            Some('{') => self.parse_object(heap, depth + 1),
            Some(c) if c == '-' || c.is_ascii_digit() => self.parse_number(),
            Some(other) => Err(format!("Unexpected character '{other}' in JSON")),
            None => Err("Unexpected end of JSON input".to_string()),
        }
    }

    fn expect_lit(&mut self, lit: &str) -> Result<(), String> {
        for expected in lit.chars() {
            if self.bump() != Some(expected) {
                return Err(format!("Expected '{lit}' in JSON"));
            }
        }
        Ok(())
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.bump() != Some('"') {
            return Err("Expected '\"' in JSON string".to_string());
        }
        let mut out = String::new();
        while let Some(ch) = self.bump() {
            match ch {
                '"' => return Ok(out),
                '\\' => match self.bump() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('/') => out.push('/'),
                    Some('b') => out.push('\x08'),
                    Some('f') => out.push('\x0C'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('u') => {
                        let mut hex = String::with_capacity(4);
                        for _ in 0..4 {
                            let c = self.bump().ok_or("Incomplete \\u escape in JSON")?;
                            hex.push(c);
                        }
                        let code = u32::from_str_radix(&hex, 16)
                            .map_err(|_| "Invalid \\u hex escape in JSON".to_string())?;
                        if let Some(u) = char::from_u32(code) {
                            out.push(u);
                        }
                    }
                    _ => return Err("Invalid escape in JSON string".to_string()),
                },
                c if (c as u32) < 0x20 => {
                    return Err("Control character in JSON string".to_string());
                }
                c => out.push(c),
            }
        }
        Err("Unterminated JSON string".to_string())
    }

    fn parse_number(&mut self) -> Result<PyVal, String> {
        let start = self.pos;
        if self.peek() == Some('-') {
            self.bump();
        }
        let mut is_float = false;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.bump();
        }
        if self.peek() == Some('.') {
            is_float = true;
            self.bump();
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.bump();
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            is_float = true;
            self.bump();
            if matches!(self.peek(), Some('+' | '-')) {
                self.bump();
            }
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.bump();
            }
        }
        let s: String = self.chars[start..self.pos].iter().collect();
        if is_float {
            let f = s
                .parse::<f64>()
                .map_err(|_| format!("Invalid JSON float `{s}`"))?;
            Ok(PyVal::Float(f))
        } else {
            let n = s
                .parse::<i64>()
                .map_err(|_| format!("Invalid JSON int `{s}`"))?;
            Ok(PyVal::Int(n))
        }
    }

    fn parse_array(&mut self, heap: &mut Heap, depth: usize) -> Result<PyVal, String> {
        self.bump(); // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(']') {
            self.bump();
            let id = heap
                .alloc(HeapObj::List(items))
                .map_err(|l| format!("memory limit {l} exceeded"))?;
            return Ok(PyVal::Handle(id));
        }
        loop {
            if items.len() >= MAX_SEQ_LEN {
                return Err("MemoryError: JSON array length limit exceeded".to_string());
            }
            items.push(self.parse_value(heap, depth)?);
            self.skip_ws();
            match self.peek() {
                Some(',') => {
                    self.bump();
                }
                Some(']') => {
                    self.bump();
                    break;
                }
                _ => return Err("Expected ',' or ']' in JSON array".to_string()),
            }
        }
        let id = heap
            .alloc(HeapObj::List(items))
            .map_err(|l| format!("MemoryError: memory limit {l} exceeded"))?;
        Ok(PyVal::Handle(id))
    }

    fn parse_object(&mut self, heap: &mut Heap, depth: usize) -> Result<PyVal, String> {
        self.bump(); // '{'
        let mut entries = Vec::new();
        self.skip_ws();
        if self.peek() == Some('}') {
            self.bump();
            let id = heap
                .alloc(HeapObj::Dict(entries))
                .map_err(|l| format!("MemoryError: memory limit {l} exceeded"))?;
            return Ok(PyVal::Handle(id));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.bump() != Some(':') {
                return Err("Expected ':' in JSON object".to_string());
            }
            let val = self.parse_value(heap, depth)?;
            let pk = PyKey::Str(key);
            if let Some(pos) = entries.iter().position(|(k, _)| k == &pk) {
                entries[pos].1 = val;
            } else {
                if entries.len() >= MAX_SEQ_LEN {
                    return Err("MemoryError: JSON object size limit exceeded".to_string());
                }
                entries.push((pk, val));
            }
            self.skip_ws();
            match self.peek() {
                Some(',') => {
                    self.bump();
                }
                Some('}') => {
                    self.bump();
                    break;
                }
                _ => return Err("Expected ',' or '}' in JSON object".to_string()),
            }
        }
        let id = heap
            .alloc(HeapObj::Dict(entries))
            .map_err(|l| format!("MemoryError: memory limit {l} exceeded"))?;
        Ok(PyVal::Handle(id))
    }
}
