//! Microsoft declarative-workflow expression language.
//!
//! Observed in `microsoft/agent-framework` samples:
//!   - `=System.ConversationId`, `=Local.ServiceParameters.IsResolved`
//!   - `=Not(Local.A) And Not(Local.B)` (multi-line, capitalized keywords)
//!   - `=Local.TeamName = "Windows Support"` (leading `=`, then comparison)
//!   - `UserMessage(Local.ServiceParameters.IssueDescription)`
//!   - Interpolation in activities: `"Created ticket #{Local.TicketParameters.TicketId}"`,
//!     `Routing to {Local.RoutingParameters.TeamName}`
//!
//! Grammar:
//!   expr   := or
//!   or     := and ("Or" and)*
//!   and    := cmp ("And" cmp)*
//!   cmp    := concat (("=" | "<>" | "!=" | "<" | ">" | "<=" | ">=") concat)?
//!   concat := add ("&" add)*
//!   add    := mul (("+" | "-") mul)*
//!   mul    := unary (("*" | "/" | "%") unary)*
//!   unary  := ("Not" "(" expr ")") | ("-" unary) | primary
//!   primary:= call | path | string | interp-string | number | bool
//!            | "[" expr ("," expr)* "]" | "{" key ":" expr ("," key ":" expr)* "}"
//!   call   := Ident "(" expr ("," expr)* ")"
//!   path   := Ident ("." Ident)*

use serde_json::Value;
use std::collections::HashMap;

/// The three scopes an expression can read, plus an optional element frame
/// pushed by `ForAll` so lambdas can use bare field names (`name`,
/// `description`) against the current collection element.
pub struct Scopes<'a> {
    pub local: &'a Value,
    pub system: &'a Value,
    pub env: &'a HashMap<String, String>,
    pub element: Option<&'a Value>,
}

impl<'a> Scopes<'a> {
    pub fn root(local: &'a Value, system: &'a Value, env: &'a HashMap<String, String>) -> Self {
        Scopes { local, system, env, element: None }
    }
}

impl<'a> Scopes<'a> {
    pub fn resolve(&self, scope: &str, rest: &[String]) -> Option<Value> {
        match scope {
            "Local" => descend(self.local, rest),
            "System" => descend(self.system, rest),
            "Env" => {
                if rest.len() == 1 {
                    self.env.get(&rest[0]).map(|s| Value::String(s.clone()))
                } else {
                    None
                }
            }
            _ => None,
        }
    }
}

fn descend(v: &Value, path: &[String]) -> Option<Value> {
    let mut cur = v;
    for seg in path {
        cur = cur.get(seg.as_str())?;
    }
    Some(cur.clone())
}

/// Resolve a SetVariable/SetTextVariable `value` from its YAML form:
/// `=expr` evaluates, other strings interpolate `{...}` templates,
/// non-string scalars land literally.
pub fn yaml_value(v: &serde_yaml::Value, scopes: &Scopes) -> Result<Value, String> {
    match v {
        serde_yaml::Value::String(s) => {
            if s.starts_with('=') {
                eval_expr(s, scopes)
            } else {
                Ok(Value::String(interpolate(s, scopes)?))
            }
        }
        serde_yaml::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(Value::from(i))
            } else if let Some(u) = n.as_u64() {
                Ok(Value::from(u))
            } else if let Some(f) = n.as_f64() {
                Ok(serde_json::Number::from_f64(f)
                    .map(Value::Number)
                    .unwrap_or(Value::Null))
            } else {
                Ok(Value::Null)
            }
        }
        serde_yaml::Value::Bool(b) => Ok(Value::Bool(*b)),
        serde_yaml::Value::Null => Ok(Value::Null),
        serde_yaml::Value::Sequence(seq) => {
            seq.iter().map(|x| yaml_value(x, scopes)).collect::<Result<Vec<_>, _>>()
                .map(Value::Array)
        }
        serde_yaml::Value::Mapping(map) => {
            let mut out = serde_json::Map::new();
            for (k, val) in map {
                let key = match k {
                    serde_yaml::Value::String(s) => s.clone(),
                    other => val_to_string(&yaml_value(other, scopes)?),
                };
                out.insert(key, yaml_value(val, scopes)?);
            }
            Ok(Value::Object(out))
        }
        serde_yaml::Value::Tagged(t) => yaml_value(&t.value, scopes),
    }
}

/// Set `Local.a.b.c` inside a mutable local object. Missing objects are created.
pub fn set_path(local: &mut Value, dotted: &str, val: Value) {
    let segs: Vec<&str> = dotted.split('.').collect();
    let segs = if segs.first() == Some(&"Local") { &segs[1..] } else { &segs[..] };
    if segs.is_empty() {
        return;
    }
    let mut cur = local;
    for seg in &segs[..segs.len() - 1] {
        if cur.get(seg).is_none() || !cur.get(seg).unwrap().is_object() {
            cur[*seg] = Value::Object(Default::default());
        }
        cur = cur.get_mut(seg).unwrap();
    }
    cur[segs[segs.len() - 1]] = val;
}

// ---------------------------------------------------------------------------
// Tokenizer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Str(String),
    Interp(Vec<InterpPart>),
    Num(f64),
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Dot,
    Colon,
    Amp,
    AmpAmp,
    PipePipe,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
}

#[derive(Debug, Clone, PartialEq)]
enum InterpPart {
    Lit(String),
    Expr(Vec<Tok>),
}

fn tokenize(src: &str) -> Result<Vec<Tok>, String> {
    let mut toks = Vec::new();
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        match c {
            '(' => { toks.push(Tok::LParen); i += 1; }
            ')' => { toks.push(Tok::RParen); i += 1; }
            '[' => { toks.push(Tok::LBracket); i += 1; }
            ']' => { toks.push(Tok::RBracket); i += 1; }
            '{' => { toks.push(Tok::LBrace); i += 1; }
            '}' => { toks.push(Tok::RBrace); i += 1; }
            ',' => { toks.push(Tok::Comma); i += 1; }
            '.' => { toks.push(Tok::Dot); i += 1; }
            ':' => { toks.push(Tok::Colon); i += 1; }
            '&' => {
                if i + 1 < chars.len() && chars[i + 1] == '&' {
                    toks.push(Tok::AmpAmp); i += 2;
                } else {
                    toks.push(Tok::Amp); i += 1;
                }
            }
            '|' if i + 1 < chars.len() && chars[i + 1] == '|' => {
                toks.push(Tok::PipePipe); i += 2;
            }
            '+' => { toks.push(Tok::Plus); i += 1; }
            '-' => { toks.push(Tok::Minus); i += 1; }
            '*' => { toks.push(Tok::Star); i += 1; }
            '/' => { toks.push(Tok::Slash); i += 1; }
            '%' => { toks.push(Tok::Percent); i += 1; }
            // $"...": interpolated string; {expr} segments are tokenized inline.
            '$' if i + 1 < chars.len() && (chars[i + 1] == '"' || chars[i + 1] == '\'') => {
                let quote = chars[i + 1];
                i += 2;
                let mut parts = Vec::new();
                let mut lit = String::new();
                while i < chars.len() && chars[i] != quote {
                    if chars[i] == '{' {
                        if !lit.is_empty() {
                            parts.push(InterpPart::Lit(std::mem::take(&mut lit)));
                        }
                        let (inner, ni) = take_brace_str(&chars, i + 1)?;
                        parts.push(InterpPart::Expr(tokenize(&inner)?));
                        i = ni;
                    } else {
                        lit.push(chars[i]);
                        i += 1;
                    }
                }
                if i >= chars.len() {
                    return Err("unterminated interpolated string".into());
                }
                i += 1;
                if !lit.is_empty() {
                    parts.push(InterpPart::Lit(lit));
                }
                toks.push(Tok::Interp(parts));
            }
            '"' => {
                i += 1;
                let mut s = String::new();
                while i < chars.len() && chars[i] != '"' {
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        i += 1;
                        s.push(match chars[i] {
                            'n' => '\n', 't' => '\t', '"' => '"', '\\' => '\\',
                            x => x,
                        });
                    } else {
                        s.push(chars[i]);
                    }
                    i += 1;
                }
                if i >= chars.len() {
                    return Err("unterminated string".into());
                }
                i += 1;
                toks.push(Tok::Str(s));
            }
            '\'' => {
                i += 1;
                let mut s = String::new();
                while i < chars.len() && chars[i] != '\'' {
                    s.push(chars[i]);
                    i += 1;
                }
                if i >= chars.len() {
                    return Err("unterminated string".into());
                }
                i += 1;
                toks.push(Tok::Str(s));
            }
            '=' => { toks.push(Tok::Eq); i += 1; }
            '!' if i + 1 < chars.len() && chars[i + 1] == '=' => {
                toks.push(Tok::Ne); i += 2;
            }
            '<' if i + 1 < chars.len() && chars[i + 1] == '>' => {
                toks.push(Tok::Ne); i += 2;
            }
            '<' if i + 1 < chars.len() && chars[i + 1] == '=' => {
                toks.push(Tok::Le); i += 2;
            }
            '>' if i + 1 < chars.len() && chars[i + 1] == '=' => {
                toks.push(Tok::Ge); i += 2;
            }
            '<' => { toks.push(Tok::Lt); i += 1; }
            '>' => { toks.push(Tok::Gt); i += 1; }
            _ if c.is_alphabetic() || c == '_' => {
                let mut s = String::new();
                while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                    s.push(chars[i]);
                    i += 1;
                }
                toks.push(Tok::Ident(s));
            }
            _ if c.is_ascii_digit() => {
                let mut s = String::new();
                while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                    s.push(chars[i]);
                    i += 1;
                }
                toks.push(Tok::Num(s.parse::<f64>().map_err(|_| "bad number")?));
            }
            _ => return Err(format!("unexpected char '{c}'")),
        }
    }
    Ok(toks)
}

// ---------------------------------------------------------------------------
// AST + parser
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum Ast {
    Path(Vec<String>),
    Str(String),
    Num(f64),
    Bool(bool),
    Array(Vec<Ast>),
    Object(Vec<(String, Ast)>),
    Not(Box<Ast>),
    Neg(Box<Ast>),
    /// Member access on any value: `First(...).name`, `Local.A.B`.
    Field(Box<Ast>, String),
    Arith(ArithOp, Box<Ast>, Box<Ast>),
    And(Box<Ast>, Box<Ast>),
    Or(Box<Ast>, Box<Ast>),
    Cmp(CmpOp, Box<Ast>, Box<Ast>),
    Call(String, Vec<Ast>),
}

#[derive(Debug)]
enum CmpOp { Eq, Ne, Lt, Gt, Le, Ge }

#[derive(Debug)]
enum ArithOp { Add, Sub, Mul, Div, Mod }

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> { self.toks.get(self.pos) }
    fn next(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.pos).cloned();
        if t.is_some() { self.pos += 1; }
        t
    }
    fn expect(&mut self, want: &Tok) -> Result<(), String> {
        match self.next() {
            Some(t) if &t == want => Ok(()),
            other => Err(format!("expected {want:?}, got {other:?}")),
        }
    }

    fn parse_expr(&mut self) -> Result<Ast, String> { self.parse_or() }

    fn parse_or(&mut self) -> Result<Ast, String> {
        let mut node = self.parse_and()?;
        loop {
            let is_or = matches!(self.peek(), Some(Tok::Ident(s)) if s == "Or")
                || matches!(self.peek(), Some(Tok::PipePipe));
            if !is_or {
                break;
            }
            self.next();
            let rhs = self.parse_and()?;
            node = Ast::Or(Box::new(node), Box::new(rhs));
        }
        Ok(node)
    }

    fn parse_and(&mut self) -> Result<Ast, String> {
        let mut node = self.parse_cmp()?;
        loop {
            let is_and = matches!(self.peek(), Some(Tok::Ident(s)) if s == "And")
                || matches!(self.peek(), Some(Tok::AmpAmp));
            if !is_and {
                break;
            }
            self.next();
            let rhs = self.parse_cmp()?;
            node = Ast::And(Box::new(node), Box::new(rhs));
        }
        Ok(node)
    }

    fn parse_cmp(&mut self) -> Result<Ast, String> {
        let lhs = self.parse_concat()?;
        let op = match self.peek() {
            Some(Tok::Eq) => CmpOp::Eq,
            Some(Tok::Ne) => CmpOp::Ne,
            Some(Tok::Lt) => CmpOp::Lt,
            Some(Tok::Gt) => CmpOp::Gt,
            Some(Tok::Le) => CmpOp::Le,
            Some(Tok::Ge) => CmpOp::Ge,
            _ => return Ok(lhs),
        };
        self.next();
        let rhs = self.parse_concat()?;
        Ok(Ast::Cmp(op, Box::new(lhs), Box::new(rhs)))
    }

    fn parse_concat(&mut self) -> Result<Ast, String> {
        let mut node = self.parse_add()?;
        while matches!(self.peek(), Some(Tok::Amp)) {
            self.next();
            let rhs = self.parse_add()?;
            node = Ast::Call("Concat".into(), vec![node, rhs]);
        }
        Ok(node)
    }

    fn parse_add(&mut self) -> Result<Ast, String> {
        let mut node = self.parse_mul()?;
        loop {
            let op = match self.peek() {
                Some(Tok::Plus) => ArithOp::Add,
                Some(Tok::Minus) => ArithOp::Sub,
                _ => break,
            };
            self.next();
            let rhs = self.parse_mul()?;
            node = Ast::Arith(op, Box::new(node), Box::new(rhs));
        }
        Ok(node)
    }

    fn parse_mul(&mut self) -> Result<Ast, String> {
        let mut node = self.parse_unary()?;
        loop {
            let op = match self.peek() {
                Some(Tok::Star) => ArithOp::Mul,
                Some(Tok::Slash) => ArithOp::Div,
                Some(Tok::Percent) => ArithOp::Mod,
                _ => break,
            };
            self.next();
            let rhs = self.parse_unary()?;
            node = Ast::Arith(op, Box::new(node), Box::new(rhs));
        }
        Ok(node)
    }

    fn parse_unary(&mut self) -> Result<Ast, String> {
        if matches!(self.peek(), Some(Tok::Ident(s)) if s == "Not") {
            self.next();
            self.expect(&Tok::LParen)?;
            let e = self.parse_expr()?;
            self.expect(&Tok::RParen)?;
            return Ok(Ast::Not(Box::new(e)));
        }
        if matches!(self.peek(), Some(Tok::Minus)) {
            self.next();
            let e = self.parse_unary()?;
            return Ok(Ast::Neg(Box::new(e)));
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<Ast, String> {
        let mut node = self.parse_primary()?;
        while matches!(self.peek(), Some(Tok::Dot)) {
            self.next();
            match self.next() {
                Some(Tok::Ident(field)) => node = Ast::Field(Box::new(node), field),
                other => return Err(format!("expected field name after '.', got {other:?}")),
            }
        }
        Ok(node)
    }

    fn parse_primary(&mut self) -> Result<Ast, String> {
        match self.next() {
            Some(Tok::LParen) => {
                let e = self.parse_expr()?;
                self.expect(&Tok::RParen)?;
                Ok(e)
            }
            Some(Tok::Str(s)) => Ok(Ast::Str(s)),
            Some(Tok::Interp(parts)) => {
                // Desugar $"a{b}c" into Concat("a", b, "c").
                let mut args = Vec::new();
                for p in parts {
                    match p {
                        InterpPart::Lit(s) => args.push(Ast::Str(s)),
                        InterpPart::Expr(toks) => {
                            let mut sub = Parser { toks, pos: 0 };
                            let e = sub.parse_expr()?;
                            if sub.pos != sub.toks.len() {
                                return Err("trailing tokens in interpolated segment".into());
                            }
                            args.push(e);
                        }
                    }
                }
                if args.is_empty() {
                    Ok(Ast::Str(String::new()))
                } else {
                    Ok(Ast::Call("Concat".into(), args))
                }
            }
            Some(Tok::LBracket) => {
                let mut items = Vec::new();
                if !matches!(self.peek(), Some(Tok::RBracket)) {
                    loop {
                        items.push(self.parse_expr()?);
                        if matches!(self.peek(), Some(Tok::Comma)) {
                            self.next();
                        } else {
                            break;
                        }
                    }
                }
                self.expect(&Tok::RBracket)?;
                Ok(Ast::Array(items))
            }
            Some(Tok::LBrace) => {
                let mut pairs = Vec::new();
                if !matches!(self.peek(), Some(Tok::RBrace)) {
                    loop {
                        let key = match self.next() {
                            Some(Tok::Ident(s)) | Some(Tok::Str(s)) => s,
                            other => return Err(format!("expected object key, got {other:?}")),
                        };
                        self.expect(&Tok::Colon)?;
                        let val = self.parse_expr()?;
                        pairs.push((key, val));
                        if matches!(self.peek(), Some(Tok::Comma)) {
                            self.next();
                        } else {
                            break;
                        }
                    }
                }
                self.expect(&Tok::RBrace)?;
                Ok(Ast::Object(pairs))
            }
            Some(Tok::Num(n)) => Ok(Ast::Num(n)),
            Some(Tok::Ident(name)) => {
                if name == "true" { return Ok(Ast::Bool(true)); }
                if name == "false" { return Ok(Ast::Bool(false)); }
                if matches!(self.peek(), Some(Tok::LParen)) {
                    self.next();
                    let mut args = Vec::new();
                    if !matches!(self.peek(), Some(Tok::RParen)) {
                        loop {
                            args.push(self.parse_expr()?);
                            if matches!(self.peek(), Some(Tok::Comma)) {
                                self.next();
                            } else {
                                break;
                            }
                        }
                    }
                    self.expect(&Tok::RParen)?;
                    Ok(Ast::Call(name, args))
                } else {
                    let mut segs = vec![name];
                    while matches!(self.peek(), Some(Tok::Dot)) {
                        self.next();
                        match self.next() {
                            Some(Tok::Ident(s)) => segs.push(s),
                            other => return Err(format!("expected identifier after '.', got {other:?}")),
                        }
                    }
                    Ok(Ast::Path(segs))
                }
            }
            other => Err(format!("unexpected token {other:?}")),
        }
    }
}

// ---------------------------------------------------------------------------
// Evaluation
// ---------------------------------------------------------------------------

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.parse::<f64>().ok(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

fn cmp_eq(a: &Value, b: &Value) -> bool {
    if let (Some(x), Some(y)) = (num(a), num(b)) {
        return (x - y).abs() < f64::EPSILON;
    }
    a == b
}

fn eval_ast(ast: &Ast, scopes: &Scopes) -> Result<Value, String> {
    match ast {
        Ast::Path(segs) => {
            // ForAll lambdas: bare field names resolve against the element first.
            if segs.len() == 1 {
                if let Some(el) = scopes.element {
                    if let Some(v) = el.get(&segs[0]) {
                        return Ok(v.clone());
                    }
                }
            }
            let (scope, rest) = segs.split_first().ok_or("empty path")?;
            Ok(scopes.resolve(scope, rest).unwrap_or(Value::Null))
        }
        Ast::Str(s) => Ok(Value::String(s.clone())),
        Ast::Field(obj, field) => {
            let v = eval_ast(obj, scopes)?;
            Ok(v.get(field).cloned().unwrap_or(Value::Null))
        }
        Ast::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for it in items {
                out.push(eval_ast(it, scopes)?);
            }
            Ok(Value::Array(out))
        }
        Ast::Object(pairs) => {
            let mut map = serde_json::Map::with_capacity(pairs.len());
            for (k, v) in pairs {
                map.insert(k.clone(), eval_ast(v, scopes)?);
            }
            Ok(Value::Object(map))
        }
        Ast::Num(n) => Ok(Value::Number(
            serde_json::Number::from_f64(*n).ok_or("non-finite number")?,
        )),
        Ast::Bool(b) => Ok(Value::Bool(*b)),
        Ast::Not(e) => Ok(Value::Bool(!truthy(&eval_ast(e, scopes)?))),
        Ast::Neg(e) => {
            let v = eval_ast(e, scopes)?;
            num(&v)
                .and_then(|f| serde_json::Number::from_f64(-f))
                .map(Value::Number)
                .ok_or_else(|| "unary minus on non-number".to_string())
        }
        Ast::Arith(op, a, b) => {
            let x = eval_ast(a, scopes)?;
            let y = eval_ast(b, scopes)?;
            match (num(&x), num(&y)) {
                (Some(p), Some(q)) => {
                    let r = match op {
                        ArithOp::Add => p + q,
                        ArithOp::Sub => p - q,
                        ArithOp::Mul => p * q,
                        ArithOp::Div => {
                            if q == 0.0 {
                                return Err("division by zero".to_string());
                            }
                            p / q
                        }
                        ArithOp::Mod => {
                            if q == 0.0 {
                                return Err("modulo by zero".to_string());
                            }
                            p % q
                        }
                    };
                    // Keep integers integral.
                    if r.fract() == 0.0 && r.abs() < 9e15 {
                        Ok(Value::from(r as i64))
                    } else {
                        serde_json::Number::from_f64(r)
                            .map(Value::Number)
                            .ok_or_else(|| "non-finite arithmetic result".to_string())
                    }
                }
                // `+` degrades to concatenation on non-numbers (pragmatic).
                _ if matches!(op, ArithOp::Add) => {
                    Ok(Value::String(val_to_string(&x) + &val_to_string(&y)))
                }
                _ => Err("arithmetic on non-numbers".to_string()),
            }
        }
        Ast::And(a, b) => Ok(Value::Bool(truthy(&eval_ast(a, scopes)?) && truthy(&eval_ast(b, scopes)?))),
        Ast::Or(a, b) => Ok(Value::Bool(truthy(&eval_ast(a, scopes)?) || truthy(&eval_ast(b, scopes)?))),
        Ast::Cmp(op, a, b) => {
            let x = eval_ast(a, scopes)?;
            let y = eval_ast(b, scopes)?;
            let r = match op {
                CmpOp::Eq => cmp_eq(&x, &y),
                CmpOp::Ne => !cmp_eq(&x, &y),
                CmpOp::Lt | CmpOp::Gt | CmpOp::Le | CmpOp::Ge => {
                    let (nx, ny) = (num(&x), num(&y));
                    match (nx, ny) {
                        (Some(p), Some(q)) => match op {
                            CmpOp::Lt => p < q,
                            CmpOp::Gt => p > q,
                            CmpOp::Le => p <= q,
                            CmpOp::Ge => p >= q,
                            _ => unreachable!(),
                        },
                        _ => {
                            let (sx, sy) = (val_to_string(&x), val_to_string(&y));
                            match op {
                                CmpOp::Lt => sx < sy,
                                CmpOp::Gt => sx > sy,
                                CmpOp::Le => sx <= sy,
                                CmpOp::Ge => sx >= sy,
                                _ => unreachable!(),
                            }
                        }
                    }
                }
            };
            Ok(Value::Bool(r))
        }
        Ast::Call(name, args) => {
            // ForAll is lazy in its lambda: evaluate per element with a frame.
            if name == "ForAll" {
                if args.len() != 2 {
                    return Err("ForAll(collection, lambda) needs 2 args".into());
                }
                let coll = eval_ast(&args[0], scopes)?;
                let arr = coll.as_array().ok_or("ForAll over non-array")?;
                let mut out = Vec::with_capacity(arr.len());
                for el in arr {
                    let inner = Scopes {
                        local: scopes.local,
                        system: scopes.system,
                        env: scopes.env,
                        element: Some(el),
                    };
                    out.push(eval_ast(&args[1], &inner)?);
                }
                return Ok(Value::Array(out));
            }
            let vals: Result<Vec<Value>, String> =
                args.iter().map(|a| eval_ast(a, scopes)).collect();
            let vals = vals?;
            match name.as_str() {
                // Builds a user message payload from the argument, as in the
                // CustomerSupport sample (`messages: =UserMessage(...)`).
                "UserMessage" => Ok(vals.into_iter().next().unwrap_or(Value::Null)),
                // First element of an array (DeepResearch: =First(Local.NextSpeaker).name).
                "First" => Ok(vals.into_iter().next()
                    .and_then(|v| v.as_array().and_then(|a| a.first().cloned()))
                    .unwrap_or(Value::Null)),
                // Row count of a table/array.
                "CountRows" => Ok(Value::from(
                    vals.into_iter().next()
                        .and_then(|v| v.as_array().map(|a| a.len() as i64))
                        .unwrap_or(0),
                )),
                // Search(table, text, column): rows whose column contains text.
                "Search" => {
                    let mut it = vals.into_iter();
                    let table = it.next().unwrap_or(Value::Null);
                    let needle = it.next().map(|v| val_to_string(&v).to_lowercase()).unwrap_or_default();
                    let column = it.next().map(|v| val_to_string(&v)).unwrap_or_default();
                    let rows: Vec<Value> = table.as_array().cloned().unwrap_or_default()
                        .into_iter()
                        .filter(|row| {
                            row.get(&column)
                                .map(|v| val_to_string(v).to_lowercase().contains(&needle))
                                .unwrap_or(false)
                        })
                        .collect();
                    Ok(Value::Array(rows))
                }
                // Extract readable text from a message-shaped value.
                "MessageText" => {
                    let v = vals.into_iter().next().unwrap_or(Value::Null);
                    match &v {
                        Value::Object(o) => {
                            for k in ["text", "content", "message"] {
                                if let Some(s) = o.get(k) {
                                    if !matches!(s, Value::Null) {
                                        return Ok(Value::String(val_to_string(s)));
                                    }
                                }
                            }
                            Ok(Value::String(val_to_string(&v)))
                        }
                        _ => Ok(Value::String(val_to_string(&v))),
                    }
                }
                "Concat" => {
                    // Join form: Concat(array, sep) or Concat(array, _, sep)
                    // (DeepResearch sample); otherwise plain concatenation.
                    if let Some(Value::Array(arr)) = vals.first() {
                        if vals.len() >= 2 {
                            if let Some(Value::String(sep)) = vals.last() {
                                let parts: Vec<String> =
                                    arr.iter().map(val_to_string).collect();
                                return Ok(Value::String(parts.join(sep)));
                            }
                        }
                    }
                    Ok(Value::String(
                        vals.iter().map(val_to_string).collect::<Vec<_>>().join(""),
                    ))
                }
                _ => Err(format!("unknown function '{name}'")),
            }
        }
    }
}

pub fn val_to_string(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// Evaluate a full expression. A leading `=` is stripped; without it the
/// source is treated as a path/literal expression directly.
pub fn eval_expr(src: &str, scopes: &Scopes) -> Result<Value, String> {
    let body = src.strip_prefix('=').unwrap_or(src).trim();
    if body.is_empty() {
        return Ok(Value::Null);
    }
    let toks = tokenize(body)?;
    let mut p = Parser { toks, pos: 0 };
    let ast = p.parse_expr()?;
    if p.pos != p.toks.len() {
        return Err(format!("trailing tokens at {:?}", &p.toks[p.pos..]));
    }
    eval_ast(&ast, scopes)
}

/// Evaluate as a boolean condition (truthiness of the expression value).
pub fn eval_condition(src: &str, scopes: &Scopes) -> Result<bool, String> {
    Ok(truthy(&eval_expr(src, scopes)?))
}

/// Interpolate `{Local.X}` and `#{Local.X}` segments in a template string.
/// A leading `=` makes the whole string a single expression instead.
pub fn interpolate(src: &str, scopes: &Scopes) -> Result<String, String> {
    if let Some(body) = src.strip_prefix('=') {
        return Ok(val_to_string(&eval_expr(body, scopes)?));
    }
    let mut out = String::new();
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '#' && i + 1 < chars.len() && chars[i + 1] == '{' {
            let (s, ni) = take_brace(&chars, i + 2)?;
            out.push_str(&val_to_string(&eval_expr(&s, scopes)?));
            i = ni;
        } else if chars[i] == '{' {
            let (s, ni) = take_brace(&chars, i + 1)?;
            // Only treat as interpolation if it parses as a path-ish expr.
            match eval_expr(&s, scopes) {
                Ok(v) => out.push_str(&val_to_string(&v)),
                Err(_) => {
                    out.push('{');
                    out.push_str(&s);
                    out.push('}');
                }
            }
            i = ni;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    Ok(out)
}

fn take_brace(chars: &[char], start: usize) -> Result<(String, usize), String> {
    take_brace_str(chars, start)
}

fn take_brace_str(chars: &[char], start: usize) -> Result<(String, usize), String> {
    let mut depth = 1usize;
    let mut i = start;
    let mut s = String::new();
    while i < chars.len() && depth > 0 {
        match chars[i] {
            '{' => { depth += 1; s.push(chars[i]); }
            '}' => {
                depth -= 1;
                if depth > 0 { s.push(chars[i]); }
            }
            c => s.push(c),
        }
        i += 1;
    }
    if depth != 0 {
        return Err("unbalanced braces in template".into());
    }
    Ok((s, i))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn scopes() -> (Value, Value, HashMap<String, String>, Scopes<'static>) {
        // Leaked boxes keep the test simple; values are static-shaped.
        let local: &'static Value = Box::leak(Box::new(json!({
            "ServiceParameters": {"IsResolved": false, "NeedsTicket": true,
                "IssueDescription": "PC keeps rebooting", "AttemptedResolutionSteps": ["reboot"]},
            "TicketParameters": {"TicketId": "T-123", "TeamName": "Windows Support"},
            "total": 15000
        })));
        let system: &'static Value = Box::leak(Box::new(json!({"ConversationId": "conv-1"})));
        let env: &'static HashMap<String, String> = Box::leak(Box::new(HashMap::new()));
        let s = Scopes::root(local, system, env);
        (local.clone(), system.clone(), HashMap::new(), s)
    }

    #[test]
    fn equality_with_leading_eq() {
        let (_, _, _, s) = scopes();
        assert!(eval_condition(r#"=Local.TicketParameters.TeamName = "Windows Support""#, &s).unwrap());
        assert!(!eval_condition(r#"=Local.TicketParameters.TeamName = "Mac Support""#, &s).unwrap());
    }

    #[test]
    fn not_and_multiline() {
        let (_, _, _, s) = scopes();
        let cond = "=Not(Local.ServiceParameters.IsResolved)\n And \n Not(Local.ServiceParameters.NeedsTicket)";
        assert!(!eval_condition(cond, &s).unwrap());
    }

    #[test]
    fn numeric_compare() {
        let (_, _, _, s) = scopes();
        assert!(eval_condition("=Local.total > 10000", &s).unwrap());
        assert!(!eval_condition("=Local.total <= 10000", &s).unwrap());
    }

    #[test]
    fn interpolation_styles() {
        let (_, _, _, s) = scopes();
        assert_eq!(
            interpolate("Created ticket #{Local.TicketParameters.TicketId}", &s).unwrap(),
            "Created ticket T-123"
        );
        assert_eq!(
            interpolate("=System.ConversationId", &s).unwrap(),
            "conv-1"
        );
    }

    #[test]
    fn set_path_nested() {
        let mut local = json!({});
        set_path(&mut local, "Local.ResolutionSteps", json!(["a"]));
        assert_eq!(local["ResolutionSteps"], json!(["a"]));
        set_path(&mut local, "Local.Deep.Nest", json!(1));
        assert_eq!(local["Deep"]["Nest"], json!(1));
    }

    #[test]
    fn user_message_fn() {
        let (_, _, _, s) = scopes();
        let v = eval_expr("=UserMessage(Local.ServiceParameters.IssueDescription)", &s).unwrap();
        assert_eq!(v, json!("PC keeps rebooting"));
    }

    #[test]
    fn array_object_literals() {
        let (_, _, _, s) = scopes();
        let v = eval_expr(r#"=[{name: "a"}, {name: "b"}]"#, &s).unwrap();
        assert_eq!(v, json!([{"name": "a"}, {"name": "b"}]));
    }

    #[test]
    fn amp_concat_and_interp_string() {
        let (_, _, _, s) = scopes();
        // $"..." desugars to Concat; & concatenates.
        let v = eval_expr(r#"=$"total: " & Local.total"#, &s).unwrap();
        assert_eq!(v, json!("total: 15000"));
    }

    #[test]
    fn forall_with_bare_fields() {
        let local: &'static Value = Box::leak(Box::new(json!({
            "Agents": [
                {"name": "WeatherAgent", "description": "weather"},
                {"name": "CoderAgent", "description": "code"}
            ]
        })));
        let system: &'static Value = Box::leak(Box::new(json!({})));
        let env: &'static HashMap<String, String> = Box::leak(Box::new(HashMap::new()));
        let s = Scopes::root(local, system, env);
        // DeepResearch pattern: ForAll + Concat join with separator.
        let v = eval_expr(
            r#"=Concat(ForAll(Local.Agents, $"- " & name & $": " & description), Value, "\n")"#,
            &s,
        ).unwrap();
        assert_eq!(v, json!("- WeatherAgent: weather\n- CoderAgent: code"));
    }

    #[test]
    fn message_text_fn() {
        let (_, _, _, s) = scopes();
        let v = eval_expr(r#"=MessageText(Local.TicketParameters)"#, &s).unwrap();
        assert!(v.as_str().unwrap().contains("T-123"));
    }

    #[test]
    fn arithmetic() {
        let (_, _, _, s) = scopes();
        assert_eq!(eval_expr("=Local.total + 1", &s).unwrap(), json!(15001));
        assert_eq!(eval_expr("=10 - 4", &s).unwrap(), json!(6));
        assert_eq!(eval_expr("=3 * 4", &s).unwrap(), json!(12));
        assert_eq!(eval_expr("=2 + 3 * 4", &s).unwrap(), json!(14));
        assert_eq!(eval_expr("=-5 + 8", &s).unwrap(), json!(3));
        assert!(eval_condition("=Local.total + 1 > 15000", &s).unwrap());
    }

    #[test]
    fn pipe_operators() {
        let (_, _, _, s) = scopes();
        assert!(eval_condition("=Local.total > 10000 || false", &s).unwrap());
        assert!(eval_condition("=Local.total > 10000 && true", &s).unwrap());
        assert!(!eval_condition("=Local.total > 10000 && false", &s).unwrap());
    }

    #[test]
    fn search_and_countrows() {
        let local: &'static Value = Box::leak(Box::new(json!({
            "Agents": [
                {"name": "WeatherAgent"}, {"name": "CoderAgent"}, {"name": "KnowledgeAgent"}
            ]
        })));
        let system: &'static Value = Box::leak(Box::new(json!({})));
        let env: &'static HashMap<String, String> = Box::leak(Box::new(HashMap::new()));
        let s = Scopes::root(local, system, env);
        let v = eval_expr(r#"=CountRows(Local.Agents)"#, &s).unwrap();
        assert_eq!(v, json!(3));
        let v = eval_expr(r#"=Search(Local.Agents, "coder", "name")"#, &s).unwrap();
        assert_eq!(v, json!([{"name": "CoderAgent"}]));
        let v = eval_expr(r#"=First(Search(Local.Agents, "coder", "name")).name"#, &s).unwrap();
        assert_eq!(v, json!("CoderAgent"));
    }
}
