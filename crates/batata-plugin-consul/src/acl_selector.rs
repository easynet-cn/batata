//! Go-bexpr-style selector evaluation for Consul ACL binding rules.
//!
//! Upstream builds an `authmethod.Identity` whose selectable fields are
//! `value.<claim>` (scalars) and `list.<claim>` (lists), then evaluates the
//! binding rule selector with `bexpr.CreateEvaluatorForType`. This module
//! implements the operator subset used by binding rules over the JSON claims
//! returned by JWT validation. Parse/evaluation failures never match.

use std::collections::HashMap;

use serde_json::Value;

/// Selectable claim fields derived from the verified login identity.
#[derive(Clone, Debug, Default)]
pub struct SelectorContext {
    values: HashMap<String, Value>,
    lists: HashMap<String, Value>,
}

impl SelectorContext {
    /// Builds the selectable field set. Mapped claim names are pre-populated
    /// with empty values, matching upstream `ssoauth.Validator.NewIdentity()`;
    /// verified claims then override those defaults.
    pub fn from_claims(
        claims: &HashMap<String, Value>,
        config: &Option<HashMap<String, Value>>,
    ) -> Self {
        let mut values = HashMap::new();
        let mut lists = HashMap::new();

        if let Some(config) = config {
            for name in string_map(config, "ClaimMappings").into_values() {
                values.insert(name, Value::String(String::new()));
            }
            for name in string_map(config, "ListClaimMappings").into_values() {
                lists.insert(name, Value::Array(Vec::new()));
            }
        }

        for (name, value) in claims {
            if value.is_array() {
                lists.insert(name.clone(), value.clone());
            } else {
                values.insert(name.clone(), value.clone());
            }
        }

        Self { values, lists }
    }

    /// Upstream `Identity.ProjectedVars`: scalar claim values, lowercased,
    /// exposed as `value.<name>` for `${...}` binding-name interpolation.
    pub fn projected_vars(&self) -> HashMap<String, String> {
        self.values
            .iter()
            .map(|(name, value)| (format!("value.{name}"), scalar(value).to_lowercase()))
            .collect()
    }
}

/// Validates selector syntax without evaluating it.
pub fn validate_selector(selector: &str) -> Result<(), String> {
    if selector.trim().is_empty() {
        return Ok(());
    }
    parse(selector).map(|_| ())
}

/// Evaluates a binding rule selector. An absent or empty selector matches all
/// identities, mirroring upstream `auth.Binder.Bind`.
pub fn matches_selector(selector: Option<&str>, context: &SelectorContext) -> bool {
    let selector = selector.unwrap_or("").trim();
    if selector.is_empty() {
        return true;
    }
    match parse(selector) {
        Ok(expr) => evaluate(&expr, context),
        Err(error) => {
            tracing::debug!(selector, error, "invalid ACL binding rule selector");
            false
        }
    }
}

fn string_map(config: &HashMap<String, Value>, key: &str) -> HashMap<String, String> {
    config
        .get(key)
        .and_then(Value::as_object)
        .map(|object| {
            object
                .iter()
                .filter_map(|(claim, variable)| {
                    variable
                        .as_str()
                        .map(|value| (claim.clone(), value.to_string()))
                })
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Word(String),
    Str(String),
    Num(f64),
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    Matches,
    NotMatches,
    LParen,
    RParen,
}

fn tokenize(input: &str) -> Result<Vec<Token>, String> {
    let bytes = input.as_bytes();
    let mut tokens = Vec::new();
    let mut pos = 0;

    while pos < bytes.len() {
        let byte = bytes[pos];
        match byte {
            b' ' | b'\t' | b'\n' | b'\r' => pos += 1,
            b'(' => {
                tokens.push(Token::LParen);
                pos += 1;
            }
            b')' => {
                tokens.push(Token::RParen);
                pos += 1;
            }
            b'=' if bytes.get(pos + 1) == Some(&b'=') => {
                tokens.push(Token::EqEq);
                pos += 2;
            }
            b'!' if bytes.get(pos + 1) == Some(&b'=') => {
                tokens.push(Token::NotEq);
                pos += 2;
            }
            b'=' if bytes.get(pos + 1) == Some(&b'~') => {
                tokens.push(Token::Matches);
                pos += 2;
            }
            b'!' if bytes.get(pos + 1) == Some(&b'~') => {
                tokens.push(Token::NotMatches);
                pos += 2;
            }
            b'<' if bytes.get(pos + 1) == Some(&b'=') => {
                tokens.push(Token::Le);
                pos += 2;
            }
            b'>' if bytes.get(pos + 1) == Some(&b'=') => {
                tokens.push(Token::Ge);
                pos += 2;
            }
            b'<' => {
                tokens.push(Token::Lt);
                pos += 1;
            }
            b'>' => {
                tokens.push(Token::Gt);
                pos += 1;
            }
            b'"' => {
                pos += 1;
                let mut text = String::new();
                let mut closed = false;
                while pos < bytes.len() {
                    match bytes[pos] {
                        b'\\' => {
                            let escaped = bytes
                                .get(pos + 1)
                                .ok_or_else(|| "unterminated escape in selector".to_string())?;
                            text.push(match escaped {
                                b'n' => '\n',
                                b't' => '\t',
                                b'r' => '\r',
                                other => *other as char,
                            });
                            pos += 2;
                        }
                        b'"' => {
                            pos += 1;
                            closed = true;
                            break;
                        }
                        other => {
                            text.push(other as char);
                            pos += 1;
                        }
                    }
                }
                if !closed {
                    return Err("unterminated string in selector".to_string());
                }
                tokens.push(Token::Str(text));
            }
            b'-' | b'0'..=b'9' => {
                let start = pos;
                if byte == b'-' {
                    pos += 1;
                }
                let mut seen_dot = false;
                while pos < bytes.len() {
                    match bytes[pos] {
                        b'0'..=b'9' => pos += 1,
                        b'.' if !seen_dot => {
                            seen_dot = true;
                            pos += 1;
                        }
                        _ => break,
                    }
                }
                let number = input[start..pos]
                    .parse::<f64>()
                    .map_err(|e| format!("invalid number in selector: {e}"))?;
                tokens.push(Token::Num(number));
            }
            b'A'..=b'Z' | b'a'..=b'z' | b'_' => {
                let start = pos;
                while pos < bytes.len()
                    && matches!(bytes[pos], b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-')
                {
                    pos += 1;
                }
                tokens.push(Token::Word(input[start..pos].to_string()));
            }
            other => {
                return Err(format!(
                    "unexpected character '{}' at position {}",
                    other as char, pos
                ));
            }
        }
    }

    Ok(tokens)
}

#[derive(Clone, Debug)]
enum Operand {
    Field(String),
    Literal(Value),
}

#[derive(Clone, Copy, Debug)]
enum CompareOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Matches,
    NotMatches,
}

#[derive(Clone, Debug)]
enum Expr {
    Compare {
        left: Operand,
        op: CompareOp,
        right: Operand,
    },
    In {
        needle: Operand,
        haystack: Operand,
        negated: bool,
    },
    Contains {
        haystack: Operand,
        needle: Operand,
    },
    IsEmpty {
        operand: Operand,
        negated: bool,
    },
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn word(&self, value: &str) -> bool {
        matches!(self.tokens.get(self.pos), Some(Token::Word(word)) if word.eq_ignore_ascii_case(value))
    }

    fn eat_word(&mut self, value: &str) -> bool {
        if self.word(value) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect_word(&mut self, value: &str) -> Result<(), String> {
        if self.eat_word(value) {
            Ok(())
        } else {
            Err(format!("expected '{value}' in selector"))
        }
    }

    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_and()?;
        while self.eat_word("or") {
            let right = self.parse_and()?;
            left = Expr::Or(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_not()?;
        while self.eat_word("and") {
            let right = self.parse_not()?;
            left = Expr::And(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> Result<Expr, String> {
        if self.eat_word("not") {
            return Ok(Expr::Not(Box::new(self.parse_not()?)));
        }
        if matches!(self.tokens.get(self.pos), Some(Token::LParen)) {
            self.pos += 1;
            let inner = self.parse_or()?;
            if !matches!(self.tokens.get(self.pos), Some(Token::RParen)) {
                return Err("missing ')' in selector".to_string());
            }
            self.pos += 1;
            return Ok(inner);
        }
        self.parse_predicate()
    }

    fn operand(&mut self) -> Result<Operand, String> {
        let token = self
            .tokens
            .get(self.pos)
            .cloned()
            .ok_or_else(|| "unexpected end of selector".to_string())?;
        self.pos += 1;
        match token {
            Token::Str(text) => Ok(Operand::Literal(Value::String(text))),
            Token::Num(number) => Ok(Operand::Literal(Value::from(number))),
            Token::Word(word) if word.eq_ignore_ascii_case("true") => {
                Ok(Operand::Literal(Value::Bool(true)))
            }
            Token::Word(word) if word.eq_ignore_ascii_case("false") => {
                Ok(Operand::Literal(Value::Bool(false)))
            }
            Token::Word(word) => Ok(Operand::Field(word)),
            other => Err(format!("unexpected token {other:?} in selector")),
        }
    }

    fn parse_predicate(&mut self) -> Result<Expr, String> {
        let left = self.operand()?;

        if self.eat_word("is") {
            let negated = self.eat_word("not");
            self.expect_word("empty")?;
            return Ok(Expr::IsEmpty {
                operand: left,
                negated,
            });
        }

        if self.eat_word("in") {
            let haystack = self.operand()?;
            return Ok(Expr::In {
                needle: left,
                haystack,
                negated: false,
            });
        }

        if self.eat_word("contains") {
            let needle = self.operand()?;
            return Ok(Expr::Contains {
                haystack: left,
                needle,
            });
        }

        if self.eat_word("matches") {
            return Ok(Expr::Compare {
                left,
                op: CompareOp::Matches,
                right: self.operand()?,
            });
        }

        if self.word("not") {
            self.pos += 1;
            if self.eat_word("in") {
                return Ok(Expr::In {
                    needle: left,
                    haystack: self.operand()?,
                    negated: true,
                });
            }
            if self.eat_word("matches") {
                return Ok(Expr::Compare {
                    left,
                    op: CompareOp::NotMatches,
                    right: self.operand()?,
                });
            }
            return Err("expected 'in' or 'matches' after 'not'".to_string());
        }

        let op = match self.tokens.get(self.pos) {
            Some(Token::EqEq) => CompareOp::Eq,
            Some(Token::NotEq) => CompareOp::Ne,
            Some(Token::Lt) => CompareOp::Lt,
            Some(Token::Le) => CompareOp::Le,
            Some(Token::Gt) => CompareOp::Gt,
            Some(Token::Ge) => CompareOp::Ge,
            Some(Token::Matches) => CompareOp::Matches,
            Some(Token::NotMatches) => CompareOp::NotMatches,
            _ => return Err("expected a comparison operator in selector".to_string()),
        };
        self.pos += 1;
        Ok(Expr::Compare {
            left,
            op,
            right: self.operand()?,
        })
    }
}

fn parse(input: &str) -> Result<Expr, String> {
    let mut parser = Parser {
        tokens: tokenize(input)?,
        pos: 0,
    };
    if parser.tokens.is_empty() {
        return Err("empty selector".to_string());
    }
    let expr = parser.parse_or()?;
    if parser.pos != parser.tokens.len() {
        return Err("unexpected trailing tokens in selector".to_string());
    }
    Ok(expr)
}

fn evaluate(expr: &Expr, context: &SelectorContext) -> bool {
    match expr {
        Expr::And(left, right) => evaluate(left, context) && evaluate(right, context),
        Expr::Or(left, right) => evaluate(left, context) || evaluate(right, context),
        Expr::Not(inner) => !evaluate(inner, context),
        Expr::IsEmpty { operand, negated } => {
            let empty = is_empty(&resolve(operand, context));
            if *negated { !empty } else { empty }
        }
        Expr::Compare { left, op, right } => {
            let lhs = resolve(left, context);
            let rhs = resolve(right, context);
            compare(&lhs, *op, &rhs)
        }
        Expr::In {
            needle,
            haystack,
            negated,
        } => {
            let needle = resolve(needle, context);
            let found = contains_value(&resolve(haystack, context), &needle);
            if *negated { !found } else { found }
        }
        Expr::Contains { haystack, needle } => {
            contains_value(&resolve(haystack, context), &resolve(needle, context))
        }
    }
}

fn resolve(operand: &Operand, context: &SelectorContext) -> Value {
    let Operand::Field(path) = operand else {
        let Operand::Literal(value) = operand else {
            return Value::Null;
        };
        return value.clone();
    };

    let mut parts = path.split('.');
    let head = parts.next().unwrap_or_default();
    let mut current = match head {
        "value" => context.values.get(parts.next().unwrap_or_default()),
        "list" => context.lists.get(parts.next().unwrap_or_default()),
        other => context
            .values
            .get(other)
            .or_else(|| context.lists.get(other)),
    };

    for part in parts {
        current = current.and_then(|value| value.get(part));
    }
    current.cloned().unwrap_or(Value::Null)
}

fn scalar(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn as_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.parse::<f64>().ok(),
        Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        _ => None,
    }
}

fn equal(left: &Value, right: &Value) -> bool {
    if let (Some(lhs), Some(rhs)) = (as_number(left), as_number(right)) {
        return lhs == rhs;
    }
    scalar(left) == scalar(right)
}

fn compare(left: &Value, op: CompareOp, right: &Value) -> bool {
    match op {
        CompareOp::Eq => equal(left, right),
        CompareOp::Ne => !equal(left, right),
        CompareOp::Lt | CompareOp::Le | CompareOp::Gt | CompareOp::Ge => {
            match (as_number(left), as_number(right)) {
                (Some(lhs), Some(rhs)) => match op {
                    CompareOp::Lt => lhs < rhs,
                    CompareOp::Le => lhs <= rhs,
                    CompareOp::Gt => lhs > rhs,
                    CompareOp::Ge => lhs >= rhs,
                    _ => false,
                },
                _ => {
                    let (lhs, rhs) = (scalar(left), scalar(right));
                    match op {
                        CompareOp::Lt => lhs < rhs,
                        CompareOp::Le => lhs <= rhs,
                        CompareOp::Gt => lhs > rhs,
                        CompareOp::Ge => lhs >= rhs,
                        _ => false,
                    }
                }
            }
        }
        CompareOp::Matches | CompareOp::NotMatches => {
            let pattern = scalar(right);
            let matched = regex::Regex::new(&pattern)
                .map(|regex| regex.is_match(&scalar(left)))
                .unwrap_or(false);
            if matches!(op, CompareOp::NotMatches) {
                !matched
            } else {
                matched
            }
        }
    }
}

fn contains_value(haystack: &Value, needle: &Value) -> bool {
    match haystack {
        Value::Array(values) => values.iter().any(|value| equal(value, needle)),
        Value::Object(fields) => fields.contains_key(&scalar(needle)),
        Value::String(text) => text.contains(&scalar(needle)),
        _ => false,
    }
}

fn is_empty(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => text.is_empty(),
        Value::Array(values) => values.is_empty(),
        Value::Object(fields) => fields.is_empty(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn context(claims: Vec<(&str, Value)>) -> SelectorContext {
        SelectorContext::from_claims(
            &claims
                .into_iter()
                .map(|(key, value)| (key.to_string(), value))
                .collect(),
            &None,
        )
    }

    #[test]
    fn selector_matches_scalar_and_missing_claims() {
        let context = context(vec![("service", json!("api"))]);
        assert!(matches_selector(Some("value.service == \"api\""), &context));
        assert!(!matches_selector(
            Some("value.service == \"web\""),
            &context
        ));
        // Missing mapped claims behave like upstream's pre-filled empty value.
        assert!(matches_selector(Some("value.missing == \"\""), &context));
        assert!(matches_selector(Some("list.missing is empty"), &context));
    }

    #[test]
    fn selector_supports_lists_and_regex() {
        let context = context(vec![
            ("groups", json!(["admin", "dev"])),
            ("service", json!("api")),
        ]);
        assert!(matches_selector(Some("\"admin\" in list.groups"), &context));
        assert!(!matches_selector(Some("\"ops\" in list.groups"), &context));
        assert!(matches_selector(
            Some("\"ops\" not in list.groups"),
            &context
        ));
        assert!(matches_selector(
            Some("list.groups contains \"admin\""),
            &context
        ));
        assert!(matches_selector(
            Some("value.service matches \"^a.*\""),
            &context
        ));
    }

    #[test]
    fn selector_supports_logic_precedence_and_numbers() {
        let context = context(vec![
            ("env", json!("prod")),
            ("tier", json!("3")),
            ("region", json!("cn")),
        ]);
        assert!(matches_selector(
            Some("value.env == \"dev\" or value.env == \"prod\" and value.tier >= 3"),
            &context
        ));
        assert!(!matches_selector(
            Some("(value.env == \"dev\" or value.env == \"prod\") and value.tier > 3"),
            &context
        ));
        assert!(matches_selector(
            Some("not value.region == \"us\""),
            &context
        ));
    }

    #[test]
    fn invalid_selector_never_matches() {
        let context = context(vec![("env", json!("prod"))]);
        assert!(!matches_selector(Some("value.env ="), &context));
        assert!(!matches_selector(
            Some("value.env == \"prod\" garbage"),
            &context
        ));
        assert!(!matches_selector(Some("value.env matches \"[\""), &context));
        assert!(matches_selector(None, &context));
    }

    #[test]
    fn projected_vars_are_lowercased_and_prefixed() {
        let context = SelectorContext::from_claims(
            &HashMap::from([("service".to_string(), json!("API-Gateway"))]),
            &Some(HashMap::from([(
                "ClaimMappings".to_string(),
                json!({"svc": "service", "absent": "empty_value"}),
            )])),
        );
        let vars = context.projected_vars();
        assert_eq!(vars.get("value.service"), Some(&"api-gateway".to_string()));
        assert_eq!(vars.get("value.empty_value"), Some(&String::new()));
    }

    #[test]
    fn config_prefill_is_overridden_by_verified_claims() {
        let config = Some(HashMap::from([(
            "ListClaimMappings".to_string(),
            json!({"groups": "roles"}),
        )]));
        let empty = SelectorContext::from_claims(&HashMap::new(), &config);
        assert!(matches_selector(Some("list.roles is empty"), &empty));

        let filled = SelectorContext::from_claims(
            &HashMap::from([("roles".to_string(), json!(["admin"]))]),
            &config,
        );
        assert!(matches_selector(Some("\"admin\" in list.roles"), &filled));
    }

    #[test]
    fn selector_supports_inequality_and_range_operators() {
        let context = context(vec![("env", json!("prod")), ("tier", json!("3"))]);
        assert!(matches_selector(Some("value.env != \"dev\""), &context));
        assert!(!matches_selector(Some("value.env != \"prod\""), &context));
        assert!(matches_selector(Some("value.tier < 4"), &context));
        assert!(matches_selector(Some("value.tier <= 3"), &context));
        assert!(!matches_selector(Some("value.tier < 3"), &context));
        assert!(matches_selector(Some("value.tier != 3.5"), &context));
    }

    #[test]
    fn selector_supports_negated_regex_and_nonempty() {
        let context = context(vec![
            ("service", json!("api-gateway")),
            ("groups", json!(["admin"])),
        ]);
        assert!(matches_selector(
            Some("value.service not matches \"^web\""),
            &context
        ));
        assert!(!matches_selector(
            Some("value.service not matches \"^api\""),
            &context
        ));
        assert!(matches_selector(Some("list.groups is not empty"), &context));
        assert!(!matches_selector(
            Some("value.missing is not empty"),
            &context
        ));
    }

    #[test]
    fn selector_contains_supports_string_and_object() {
        let context = context(vec![
            ("message", json!("hello world")),
            ("labels", json!({"app": "api"})),
        ]);
        assert!(matches_selector(
            Some("value.message contains \"world\""),
            &context
        ));
        assert!(matches_selector(
            Some("value.labels contains \"app\""),
            &context
        ));
        assert!(!matches_selector(
            Some("value.labels contains \"db\""),
            &context
        ));
    }

    #[test]
    fn selector_resolves_boolean_and_nested_fields() {
        let context = context(vec![
            ("enabled", json!(true)),
            ("detail", json!({"env": "prod"})),
        ]);
        assert!(matches_selector(Some("value.enabled == true"), &context));
        assert!(!matches_selector(Some("value.enabled == false"), &context));
        assert!(matches_selector(
            Some("value.detail.env == \"prod\""),
            &context
        ));
    }
}
