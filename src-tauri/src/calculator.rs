//! Bounded arithmetic for local Search.
struct Parser<'a> {
    rest: &'a [u8],
}

impl Parser<'_> {
    fn take(&mut self, byte: u8) -> bool {
        self.trim();
        if self.rest.first() != Some(&byte) {
            return false;
        }
        self.rest = &self.rest[1..];
        true
    }

    fn trim(&mut self) {
        while self.rest.first().is_some_and(u8::is_ascii_whitespace) {
            self.rest = &self.rest[1..];
        }
    }

    fn expression(&mut self) -> Option<f64> {
        let mut result = self.product()?;
        loop {
            if self.take(b'+') {
                result += self.product()?;
            } else if self.take(b'-') {
                result -= self.product()?;
            } else {
                return Some(result);
            }
        }
    }

    fn product(&mut self) -> Option<f64> {
        let mut result = self.atom()?;
        loop {
            if self.take(b'*') {
                result *= self.atom()?;
            } else if self.take(b'/') {
                result /= self.atom()?;
            } else {
                return Some(result);
            }
        }
    }

    fn atom(&mut self) -> Option<f64> {
        let sign = if self.take(b'-') { -1.0 } else { 1.0 };
        if self.take(b'(') {
            let value = self.expression()?;
            return self.take(b')').then_some(sign * value);
        }
        self.trim();
        let len = self.rest.iter().take_while(|c| c.is_ascii_digit() || **c == b'.').count();
        let value = std::str::from_utf8(&self.rest[..len]).ok()?.parse::<f64>().ok()?;
        self.rest = &self.rest[len..];
        Some(sign * value)
    }
}

pub fn evaluate(raw: &str) -> Option<f64> {
    let expression = raw.strip_prefix('=').unwrap_or(raw).trim();
    if expression.len() > 64 || (!raw.starts_with('=') && !expression.contains(['+', '-', '*', '/', '('])) {
        return None;
    }
    let mut parser = Parser { rest: expression.as_bytes() };
    let result = parser.expression()?;
    parser.trim();
    (parser.rest.is_empty() && result.is_finite()).then_some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_arithmetic_and_rejects_nonfinite_or_trailing_input() {
        assert_eq!(evaluate("2 + 3 * -(1 - 4)"), Some(11.0));
        assert_eq!(evaluate("1 / 0"), None);
        assert_eq!(evaluate("1+1 xyz"), None);
    }
}
