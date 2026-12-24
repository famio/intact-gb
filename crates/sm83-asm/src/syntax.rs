#[derive(Clone, Debug, PartialEq)]
pub enum Token {
    Ident(String),
    Number(i64),
    Str(String),
    Punct(char),
    Shl,
    Shr,
    Eq,
    Ne,
    Le,
    Ge,
    /// `%` directly followed by binary digits: a literal where a value is expected,
    /// a remainder where an operator is.
    Binary(String),
}

impl Token {
    pub fn is_ident(&self, name: &str) -> bool {
        matches!(self, Token::Ident(s) if s.eq_ignore_ascii_case(name))
    }
}

pub fn tokenize(text: &str) -> Result<Vec<Token>, String> {
    let chars: Vec<char> = text.chars().collect();
    let mut tokens: Vec<Token> = Vec::new();
    let mut i = 0;
    let take = |i: &mut usize, pred: &dyn Fn(char) -> bool| {
        let start = *i;
        while *i < chars.len() && pred(chars[*i]) {
            *i += 1;
        }
        chars[start..*i].iter().collect::<String>()
    };
    let number = |digits: String, radix: u32| {
        i64::from_str_radix(&digits, radix).map_err(|_| format!("bad number `{digits}`"))
    };
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        match c {
            ';' => break,
            c if c.is_whitespace() => i += 1,
            '"' => {
                i += 1;
                let mut s = String::new();
                loop {
                    match chars.get(i) {
                        None => return Err("unterminated string".into()),
                        Some('"') => break,
                        Some('\\') => {
                            match chars.get(i + 1) {
                                Some('n') => s.push('\n'),
                                Some(&e @ ('"' | '\\')) => s.push(e),
                                _ => return Err("unknown escape in string".into()),
                            }
                            i += 2;
                        }
                        Some(&ch) => {
                            s.push(ch);
                            i += 1;
                        }
                    }
                }
                i += 1;
                tokens.push(Token::Str(s));
            }
            '$' => {
                i += 1;
                tokens.push(Token::Number(number(
                    take(&mut i, &|c| c.is_ascii_hexdigit()),
                    16,
                )?));
            }
            '0' if matches!(next, Some('x' | 'X')) => {
                i += 2;
                tokens.push(Token::Number(number(
                    take(&mut i, &|c| c.is_ascii_hexdigit()),
                    16,
                )?));
            }
            '%' if chars[i + 1..]
                .iter()
                .take_while(|c| c.is_ascii_alphanumeric() || **c == '_')
                .all(|c| *c == '0' || *c == '1')
                && matches!(next, Some('0' | '1')) =>
            {
                i += 1;
                tokens.push(Token::Binary(take(&mut i, &|c| c == '0' || c == '1')));
            }
            c if c.is_ascii_digit() => {
                tokens.push(Token::Number(number(
                    take(&mut i, &|c| c.is_ascii_digit()),
                    10,
                )?));
            }
            c if c.is_ascii_alphabetic() || c == '_' || c == '.' => {
                tokens.push(Token::Ident(take(&mut i, &|c| {
                    c.is_ascii_alphanumeric() || c == '_' || c == '.'
                })));
            }
            '<' | '>' | '=' | '!' if matches!(next, Some('<' | '>' | '=')) => {
                let token = match (c, next) {
                    ('<', Some('<')) => Token::Shl,
                    ('>', Some('>')) => Token::Shr,
                    ('=', Some('=')) => Token::Eq,
                    ('!', Some('=')) => Token::Ne,
                    ('<', Some('=')) => Token::Le,
                    ('>', Some('=')) => Token::Ge,
                    _ => return Err(format!("unexpected `{c}`")),
                };
                i += 2;
                tokens.push(token);
            }
            '[' | ']' | '(' | ')' | ',' | '+' | '-' | '*' | '/' | '%' | '&' | '|' | '^' | '~'
            | '!' | ':' | '@' | '<' | '>' => {
                i += 1;
                tokens.push(Token::Punct(c));
            }
            _ => return Err(format!("unexpected character `{c}`")),
        }
    }
    Ok(tokens)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Or,
    Xor,
    And,
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
    Shl,
    Shr,
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
    LogicalNot,
    High,
    Low,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Num(i64),
    Sym(String),
    Here,
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
}

/// Names a local label `.x` as `scope.x`.
pub fn qualify(name: &str, scope: Option<&str>) -> Result<String, String> {
    match (name.starts_with('.'), scope) {
        (false, _) => Ok(name.to_string()),
        (true, Some(scope)) => Ok(format!("{scope}{name}")),
        (true, None) => Err(format!(
            "local label `{name}` has no global label before it"
        )),
    }
}

pub fn parse_expr(tokens: &[Token], scope: Option<&str>) -> Result<Expr, String> {
    if tokens.is_empty() {
        return Err("expected an expression".into());
    }
    let mut parser = Parser {
        tokens,
        pos: 0,
        scope,
    };
    let expr = parser.binary(0)?;
    match parser.tokens.get(parser.pos) {
        None => Ok(expr),
        Some(t) => Err(format!("unexpected {t:?} in expression")),
    }
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    scope: Option<&'a str>,
}

const LEVELS: usize = 8;

impl Parser<'_> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn op_at(&self, level: usize) -> Option<BinOp> {
        let op = match (level, self.peek()?) {
            (0, Token::Punct('|')) => BinOp::Or,
            (1, Token::Punct('^')) => BinOp::Xor,
            (2, Token::Punct('&')) => BinOp::And,
            (3, Token::Eq) => BinOp::Eq,
            (3, Token::Ne) => BinOp::Ne,
            (4, Token::Punct('<')) => BinOp::Lt,
            (4, Token::Punct('>')) => BinOp::Gt,
            (4, Token::Le) => BinOp::Le,
            (4, Token::Ge) => BinOp::Ge,
            (5, Token::Shl) => BinOp::Shl,
            (5, Token::Shr) => BinOp::Shr,
            (6, Token::Punct('+')) => BinOp::Add,
            (6, Token::Punct('-')) => BinOp::Sub,
            (7, Token::Punct('*')) => BinOp::Mul,
            (7, Token::Punct('/')) => BinOp::Div,
            (7, Token::Punct('%')) => BinOp::Rem,
            _ => return None,
        };
        Some(op)
    }

    fn binary(&mut self, level: usize) -> Result<Expr, String> {
        if level == LEVELS {
            return self.unary();
        }
        let mut lhs = self.binary(level + 1)?;
        loop {
            if level == LEVELS - 1
                && let Some(Token::Binary(digits)) = self.peek()
            {
                let divisor = digits
                    .parse()
                    .map_err(|_| format!("bad number `{digits}`"))?;
                self.pos += 1;
                lhs = Expr::Binary(BinOp::Rem, Box::new(lhs), Box::new(Expr::Num(divisor)));
                continue;
            }
            let Some(op) = self.op_at(level) else { break };
            self.pos += 1;
            let rhs = self.binary(level + 1)?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn unary(&mut self) -> Result<Expr, String> {
        let op = match self.peek() {
            Some(Token::Punct('-')) => UnOp::Neg,
            Some(Token::Punct('~')) => UnOp::Not,
            Some(Token::Punct('!')) => UnOp::LogicalNot,
            Some(Token::Punct('+')) => {
                self.pos += 1;
                return self.unary();
            }
            _ => return self.primary(),
        };
        self.pos += 1;
        Ok(Expr::Unary(op, Box::new(self.unary()?)))
    }

    fn primary(&mut self) -> Result<Expr, String> {
        let token = self.peek().cloned().ok_or("expression ends early")?;
        self.pos += 1;
        match token {
            Token::Number(n) => Ok(Expr::Num(n)),
            Token::Binary(digits) => i64::from_str_radix(&digits, 2)
                .map(Expr::Num)
                .map_err(|_| format!("bad number `%{digits}`")),
            Token::Punct('@') => Ok(Expr::Here),
            Token::Punct('(') => {
                let inner = self.binary(0)?;
                self.expect(')')?;
                Ok(inner)
            }
            Token::Ident(name) => {
                if self.peek() == Some(&Token::Punct('(')) {
                    let op = match name.to_ascii_lowercase().as_str() {
                        "high" => UnOp::High,
                        "low" => UnOp::Low,
                        _ => return Err(format!("unknown function `{name}`")),
                    };
                    self.pos += 1;
                    let arg = self.binary(0)?;
                    self.expect(')')?;
                    return Ok(Expr::Unary(op, Box::new(arg)));
                }
                Ok(Expr::Sym(qualify(&name, self.scope)?))
            }
            other => Err(format!("unexpected {other:?} in expression")),
        }
    }

    fn expect(&mut self, c: char) -> Result<(), String> {
        if self.peek() == Some(&Token::Punct(c)) {
            self.pos += 1;
            Ok(())
        } else {
            Err(format!("expected `{c}`"))
        }
    }
}
