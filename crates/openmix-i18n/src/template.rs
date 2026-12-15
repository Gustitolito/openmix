#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Token<'a> {
    Text(&'a str),
    Argument(&'a str),
}

pub(crate) struct Tokens<'a> {
    remaining: &'a str,
}

impl<'a> Tokens<'a> {
    pub(crate) fn new(template: &'a str) -> Self {
        Self {
            remaining: template,
        }
    }
}

impl<'a> Iterator for Tokens<'a> {
    type Item = Result<Token<'a>, &'static str>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining.is_empty() {
            return None;
        }
        let Some(start) = self.remaining.find(['{', '}']) else {
            return Some(Ok(Token::Text(std::mem::take(&mut self.remaining))));
        };
        if start > 0 {
            let (text, tail) = self.remaining.split_at(start);
            self.remaining = tail;
            return Some(Ok(Token::Text(text)));
        }

        let tail = std::mem::take(&mut self.remaining);
        let Some(argument) = tail.strip_prefix('{') else {
            return Some(Err("unmatched closing brace"));
        };
        let Some((name, rest)) = argument.split_once('}') else {
            return Some(Err("unclosed placeholder"));
        };
        if !is_identifier(name) {
            return Some(Err("invalid placeholder identifier"));
        }
        self.remaining = rest;
        Some(Ok(Token::Argument(name)))
    }
}

fn is_identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}
