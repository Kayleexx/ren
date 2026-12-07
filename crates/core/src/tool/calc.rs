//! A small recursive-descent arithmetic evaluator.

const MAX_LENGTH: usize = 512;
const MAX_DEPTH: u32 = 32;

pub(super) fn evaluate(expression: &str) -> Result<f64, String> {
    if expression.len() > MAX_LENGTH {
        return Err("expression is too long".to_owned());
    }
    let chars: Vec<char> = expression.chars().filter(|c| !c.is_whitespace()).collect();
    let mut parser = Parser {
        chars: &chars,
        position: 0,
    };
    let value = parser.sum(0)?;
    if parser.position != chars.len() {
        return Err("unexpected input after the expression".to_owned());
    }
    if !value.is_finite() {
        return Err("result is not a finite number".to_owned());
    }
    Ok(value)
}

struct Parser<'a> {
    chars: &'a [char],
    position: usize,
}

impl Parser<'_> {
    fn eat(&mut self, wanted: &[char]) -> Option<char> {
        let next = *self.chars.get(self.position)?;
        wanted.contains(&next).then(|| {
            self.position += 1;
            next
        })
    }

    fn sum(&mut self, depth: u32) -> Result<f64, String> {
        let mut value = self.product(depth)?;
        while let Some(operator) = self.eat(&['+', '-']) {
            let right = self.product(depth)?;
            value += if operator == '+' { right } else { -right };
        }
        Ok(value)
    }

    fn product(&mut self, depth: u32) -> Result<f64, String> {
        let mut value = self.power(depth)?;
        while let Some(operator) = self.eat(&['*', '/', '%']) {
            let right = self.power(depth)?;
            match operator {
                '*' => value *= right,
                '/' => value /= right,
                _ => value %= right,
            }
        }
        Ok(value)
    }

    fn power(&mut self, depth: u32) -> Result<f64, String> {
        if depth > MAX_DEPTH {
            return Err("expression is nested too deeply".to_owned());
        }
        if self.eat(&['-']).is_some() {
            return Ok(-self.power(depth + 1)?);
        }
        let base = self.atom(depth)?;
        match self.eat(&['^']) {
            Some(_) => Ok(base.powf(self.power(depth + 1)?)),
            None => Ok(base),
        }
    }

    fn atom(&mut self, depth: u32) -> Result<f64, String> {
        if self.eat(&['(']).is_some() {
            let value = self.sum(depth + 1)?;
            return match self.eat(&[')']) {
                Some(_) => Ok(value),
                None => Err("missing `)`".to_owned()),
            };
        }
        let start = self.position;
        while self
            .chars
            .get(self.position)
            .is_some_and(|c| c.is_ascii_digit() || *c == '.')
        {
            self.position += 1;
        }
        let number: String = self.chars[start..self.position].iter().collect();
        number.parse().map_err(|_| "expected a number".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precedence_and_rejection() {
        assert_eq!(evaluate("2 + 3 * 4 ^ 2"), Ok(50.0));
        assert_eq!(evaluate("-(2 + 3) % 3"), Ok(-2.0));
        for bad in [
            "",
            "1/0",
            "2 +",
            "(1",
            "1 2 x",
            &"(".repeat(100),
            &"-".repeat(100),
        ] {
            assert!(evaluate(bad).is_err(), "{bad}");
        }
    }
}
