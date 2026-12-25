//! Large amounts in a dictation, around FlowScribe.
//!
//! The model gets them wrong: "five million dollars" becomes "$5,000" and
//! "twenty five hundred dollars" "$25". The number check rejects that, so the
//! dictation was left uncleaned. Written as "$5 million" the model mostly keeps
//! them, so [`write_out`] does that first. When it still answers "$5,000",
//! [`restore`] puts back the one amount that can have been meant.

use crate::dictation::llm::{number_word, scale_word, unsupported_number};
use regex::{Captures, Regex};
use std::sync::LazyLock;

// Number patterns. The words of one number are joined by a space or a hyphen.
const SEP: &str = "[ -]";
const UNIT: &str = "(?:one|two|three|four|five|six|seven|eight|nine)";
const TEEN: &str = "(?:ten|eleven|twelve|thirteen|fourteen|fifteen|sixteen|seventeen|eighteen|nineteen)";
const TENS: &str = "(?:twenty|thirty|forty|fifty|sixty|seventy|eighty|ninety)";
const DIGITS: &str = r"[0-9][0-9,]*(?:\.[0-9]+)?";
// Not "pounds", which can be a weight.
const CURRENCY: &str = r"(?:[ -](?P<currency>dollars?|euros?)\b)";

fn below_100() -> String {
    format!("(?:{TENS}(?:{SEP}{UNIT})?|{TEEN}|{UNIT})")
}

fn hundreds() -> String {
    format!("(?:a|{UNIT}){SEP}hundred(?:{SEP}(?:and{SEP})?{})?", below_100())
}

fn below_1000() -> String {
    format!("(?:{}|{})", hundreds(), below_100())
}

fn pattern(text: String) -> Regex {
    Regex::new(&format!("(?i){text}")).expect("valid pattern")
}

/// "five million dollars", "$5 million", "two point five million",
/// "two billion three hundred million euros".
static MILLIONS: LazyLock<Regex> = LazyLock::new(|| {
    let (below_100, below_1000) = (below_100(), below_1000());
    let spoken = format!("{below_1000}(?:{SEP}point(?:{SEP}(?:zero|oh|{below_100}))+)?");
    pattern(format!(
        r"(?P<symbol>[$€£])?\b(?P<number>{DIGITS}|{spoken}){SEP}(?P<scale>million|billion|trillion)\b(?P<groups>(?:{SEP}{below_1000}{SEP}(?:billion|million|thousand)\b)*){CURRENCY}?"
    ))
});

/// "five hundred thousand users", "three hundred thousand dollars".
static THOUSANDS: LazyLock<Regex> = LazyLock::new(|| {
    let hundreds = hundreds();
    pattern(format!(
        r"(?P<symbol>[$€£])?\b(?P<number>[1-9][0-9][0-9]|{hundreds}){SEP}thousand\b{CURRENCY}?"
    ))
});

/// "twenty five hundred dollars", "eighteen hundred a month".
static HUNDREDS: LazyLock<Regex> = LazyLock::new(|| {
    let below_100 = below_100();
    pattern(format!(
        r"\b(?P<number>{TENS}{SEP}{UNIT}|{TEEN}){SEP}hundred\b(?:{SEP}(?:and{SEP})?(?P<rest>{below_100})\b)?{CURRENCY}?"
    ))
});

/// "five hundred dollars" of "three million five hundred dollars".
static REMAINDER: LazyLock<Regex> = LazyLock::new(|| {
    let (below_100, below_1000) = (below_100(), below_1000());
    let teen_hundreds = format!("(?:{TENS}{SEP}{UNIT}|{TEEN}){SEP}hundred(?:{SEP}(?:and{SEP})?{below_100})?");
    pattern(format!(
        r"^(?P<and>{SEP}and)?{SEP}(?P<more>{teen_hundreds}|{below_1000})\b{CURRENCY}?"
    ))
});

/// Words that make the ones before them the start of another number.
static NUMBER_GOES_ON: LazyLock<Regex> = LazyLock::new(|| {
    let below_100 = below_100();
    pattern(format!(
        r"^{SEP}(?:hundred|thousand|million|billion|trillion|point|oh|{below_100})\b"
    ))
});

/// What can make "eighteen hundred" a year, before it, or a time, after it.
static YEAR_BEFORE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"\b(?:in|since|until|till|before|after|by|around|circa|from|to|of|year|early|late) $".into())
});
static TIME_AFTER: LazyLock<Regex> = LazyLock::new(|| pattern("^ hours?\\b".into()));
static BETWEEN: LazyLock<Regex> = LazyLock::new(|| pattern(r"\bbetween $".into()));
/// "five million and fifteen hundred" is left to [`REMAINDER`].
static SCALE_AND: LazyLock<Regex> =
    LazyLock::new(|| pattern(format!(r"\b(?:thousand|million|billion|trillion){SEP}and{SEP}$")));

/// "between five and $10 million", and "five to $10 million".
static RANGES: LazyLock<[Regex; 2]> = LazyLock::new(|| {
    let low = format!("(?P<low>{DIGITS}|{})", below_1000());
    let high = r"(?P<high>(?P<symbol>[$€£])?[0-9][0-9.]* (?:million|billion|trillion)\b)";
    [
        pattern(format!(r"\b(?P<before>between ){low}(?P<join> and ){high}")),
        pattern(format!(r"\b(?P<before>){low}(?P<join> (?:to|or) ){high}")),
    ]
});

/// An amount in digits, as [`write_out`], the speech engines and the model
/// write it.
static WRITTEN: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"[$€£]?\b[0-9](?:,?[0-9])*(?:\.[0-9]+)?(?:[ -](?:thousand|million|billion|trillion)\b)?".into())
});

/// "two hundred and five" or "1,250" as a whole number.
fn whole(number: &str) -> Option<u64> {
    if number.starts_with(|c: char| c.is_ascii_digit()) {
        return number.replace(',', "").parse().ok();
    }
    number
        .to_lowercase()
        .split([' ', '-'])
        .try_fold(0, |sum, word| match word {
            "and" => Some(sum),
            "a" => Some(1),
            "hundred" => Some(sum * 100),
            _ => number_word(word).map(|(value, _)| sum + value),
        })
}

/// "two point seven five", "two point seventy five" or "2.75" as "2.75".
fn decimal(number: &str) -> Option<String> {
    let lower = number.to_lowercase().replace('-', " ");
    let Some((before, after)) = lower.split_once(" point ") else {
        return match lower.split_once('.') {
            Some(_) => Some(lower.replace(',', "")),
            None => whole(&lower).map(|n| n.to_string()),
        };
    };
    let mut digits = String::new();
    let mut tens = false;
    for word in after.split(' ') {
        let (value, is_tens) = if word == "oh" { (0, false) } else { number_word(word)? };
        if tens && value > 0 && value < 10 {
            digits.pop(); // "seventy five" is 75, not 705
        }
        digits.push_str(&value.to_string());
        tens = is_tens;
    }
    Some(format!("{}.{digits}", whole(before)?))
}

/// 1234567 as "1,234,567".
fn grouped(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// Whether `amount` is the end of a longer number ("nineteen ninety five
/// million", "zero point five million") and so can't be read alone.
fn continues_a_number(before: &str, amount: &str) -> bool {
    if before.ends_with(|c: char| c.is_ascii_digit() || matches!(c, '.' | ',' | '$' | '€' | '£')) {
        return true;
    }
    let Some(joined) = before.strip_suffix([' ', '-']) else {
        return false;
    };
    let word = joined
        .rsplit(|c: char| !c.is_alphanumeric())
        .next()
        .unwrap_or_default()
        .to_lowercase();
    if word.starts_with(|c: char| c.is_ascii_digit()) {
        // "in 2025 five million people" is two numbers.
        return amount.starts_with(|c: char| c.is_ascii_digit());
    }
    // So is "on the third five million people".
    let ordinal = word.ends_with("th") || matches!(word.as_str(), "first" | "second" | "third");
    let scale = matches!(
        word.as_str(),
        "point" | "hundred" | "thousand" | "million" | "billion" | "trillion"
    );
    scale || (!ordinal && number_word(&word).is_some())
}

/// Its symbol, from the one written or the word said.
fn symbol<'a>(found: &Captures<'a>) -> &'a str {
    match (found.name("symbol"), found.name("currency")) {
        (Some(symbol), _) => symbol.as_str(),
        (None, Some(word)) if word.as_str().to_lowercase().starts_with("euro") => "€",
        (None, Some(_)) => "$",
        (None, None) => "",
    }
}

/// `text` with each match rewritten by `write`, which is also given what
/// follows the match and says how much of that it took in.
fn replace(text: &str, pattern: &Regex, write: impl Fn(&Captures, &str) -> Option<(String, usize)>) -> String {
    let (mut out, mut copied, mut at) = (String::new(), 0, 0);
    while let Some(found) = pattern.captures_at(text, at) {
        let all = found.get(0).expect("the whole match");
        at = all.end();
        if continues_a_number(&text[..all.start()], all.as_str()) {
            continue;
        }
        if let Some((written, more)) = write(&found, &text[at..]) {
            out.push_str(&text[copied..all.start()]);
            out.push_str(&written);
            at += more;
            copied = at;
        }
    }
    out.push_str(&text[copied..]);
    out
}

/// The rest of an amount, said after its millions or thousands.
struct Remainder<'a> {
    value: u64,
    symbol: &'a str,
    length: usize,
}

/// What of `following` belongs to the amount before it. None when it could be
/// one number or two ("five million and two years later"): the amount is then
/// left as said, never cut in two.
fn remainder<'a>(before: &str, following: &'a str) -> Option<Remainder<'a>> {
    let nothing = Remainder {
        value: 0,
        symbol: "",
        length: 0,
    };
    let Some(found) = REMAINDER.captures(following) else {
        return Some(nothing);
    };
    let more = found.name("more").expect("always matched");
    if NUMBER_GOES_ON.is_match(&following[more.end()..]) {
        return Some(nothing);
    }
    let symbol = symbol(&found);
    let and = found.name("and").is_some();
    let words = more.as_str().to_lowercase();
    let sure = if symbol.is_empty() {
        !and && words.contains("hundred") && !words.starts_with("a ")
    } else {
        !(and && BETWEEN.is_match(before))
    };
    if sure {
        return Some(Remainder {
            value: whole(&words)?,
            symbol,
            length: found.get(0)?.end(),
        });
    }
    // "five million one year" is two numbers; with "and" it may be one.
    (!and).then_some(nothing)
}

/// `groups` (" two hundred thousand") as a number, each smaller than the last
/// and than `scale`.
fn sum_of(groups: &str, mut scale: u64) -> Option<u64> {
    let mut sum = 0;
    let mut words = Vec::new();
    for word in groups.split([' ', '-']).filter(|word| !word.is_empty()) {
        match scale_word(&word.to_lowercase()).filter(|&value| value > 100) {
            Some(value) if value < scale => {
                sum += whole(&words.join(" "))? * value;
                scale = value;
                words.clear();
            }
            Some(_) => return None,
            None => words.push(word),
        }
    }
    Some(sum)
}

/// 3,200,000 as "3.2 million" when three decimals say it all, else "3,200,500".
fn in_scale(total: u64, scale: u64, name: &str) -> String {
    let thousandth = scale / 1_000;
    if !total.is_multiple_of(thousandth) {
        return grouped(total);
    }
    let number = format!("{}.{:03}", total / scale, total % scale / thousandth);
    format!("{} {name}", number.trim_end_matches('0').trim_end_matches('.'))
}

/// `text` with its large amounts in the form the model keeps: "$5 million",
/// "500,000 users", "$2,500". Nothing else changes, nor do amounts that aren't
/// exact ("a few million", "half a million"). Without a currency, hundreds get
/// no comma: "fifteen hundred Main Street" is not "1,500".
pub fn write_out(text: &str) -> String {
    let text = replace(text, &MILLIONS, |found, following| {
        // "The Six Million Dollar Man" is a name.
        let name = &found["scale"];
        if name.starts_with(char::is_uppercase) {
            return None;
        }
        let number = decimal(&found["number"])?;
        let groups = &found["groups"];
        let mut symbol = symbol(found);
        // Money already ("$3 million five hundred people") is complete.
        let rest = if !symbol.is_empty() {
            None
        } else {
            let before = &text[..found.get(0)?.start()];
            Some(remainder(before, following)?)
        };
        let (more, length) = rest.as_ref().map_or((0, 0), |rest| (rest.value, rest.length));
        if symbol.is_empty() {
            symbol = rest.map_or("", |rest| rest.symbol);
        }
        if groups.is_empty() && length == 0 {
            return Some((format!("{symbol}{number} {name}"), 0));
        }
        let scale = scale_word(&name.to_lowercase())?;
        // "two point five million five hundred" is nothing to add up.
        let total = whole(&number)?
            .checked_mul(scale)?
            .checked_add(sum_of(groups, scale)?)?
            .checked_add(more)?;
        Some((format!("{symbol}{}", in_scale(total, scale, name)), length))
    });
    let text = replace(&text, &THOUSANDS, |found, following| {
        let mut symbol = symbol(found);
        let mut total = whole(&found["number"])? * 1_000;
        let mut length = 0;
        if found.name("currency").is_none() {
            let rest = remainder(&text[..found.get(0)?.start()], following)?;
            total += rest.value;
            length = rest.length;
            if symbol.is_empty() {
                symbol = rest.symbol;
            }
        }
        Some((format!("{symbol}{}", grouped(total)), length))
    });
    let text = replace(&text, &HUNDREDS, |found, following| {
        let before = &text[..found.get(0)?.start()];
        let teen = !found["number"].contains([' ', '-']);
        let year = teen && YEAR_BEFORE.is_match(before);
        if found.name("currency").is_none() && (year || TIME_AFTER.is_match(following) || SCALE_AND.is_match(before)) {
            return None;
        }
        let rest = found.name("rest").map_or(Some(0), |rest| whole(rest.as_str()))?;
        let value = whole(&found["number"])? * 100 + rest;
        // It may be a year, an address or a room: a comma only for money.
        let written = match symbol(found) {
            "" => value.to_string(),
            symbol => format!("{symbol}{}", grouped(value)),
        };
        Some((written, 0))
    });
    // "five to ten million dollars": both are millions, and both are money.
    RANGES.iter().fold(text, |text, range| {
        replace(&text, range, |found, _| {
            let symbol = found.name("symbol").map_or("", |symbol| symbol.as_str());
            let low = decimal(&found["low"])?;
            let written = format!("{}{symbol}{low}{}{}", &found["before"], &found["join"], &found["high"]);
            Some((written, 0))
        })
    })
}

/// The digits an amount starts with, without its scale: "5" of "$5 million",
/// "$5,000" and "5,000,000".
fn leading(amount: &str) -> String {
    let start = amount.find(|c: char| c.is_ascii_digit()).unwrap_or(amount.len());
    let end = amount[start..]
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, ',' | '.')))
        .map_or(amount.len(), |at| start + at);
    let mut digits = amount[start..end].trim_end_matches([',', '.']);
    while let Some(shorter) = digits.strip_suffix(",000") {
        digits = shorter;
    }
    digits.to_string()
}

/// `output`, the model's rewrite of `text`, with amounts whose scale it changed
/// ("$5,000" for "$5 million") as they are in `text`. Only a number that was
/// never said is touched, and only when one amount alone fits it. The number
/// check still decides on the result.
pub fn restore(mut output: String, text: &str) -> String {
    let amounts: Vec<&str> = WRITTEN
        .find_iter(text)
        .map(|found| found.as_str())
        .filter(|amount| amount.contains(",000") || amount.ends_with(|c: char| c.is_ascii_alphabetic()))
        .collect();
    for _ in 0..amounts.len() {
        let Some(wrong) = unsupported_number(&output, text) else {
            break;
        };
        let digits = leading(&output[wrong.clone()]);
        let mut fits: Vec<&str> = amounts
            .iter()
            .copied()
            .filter(|amount| leading(amount) == digits)
            .collect();
        fits.dedup();
        let [amount] = fits[..] else { break };
        // With the symbol before it, and a scale after it.
        let before = output[..wrong.start]
            .chars()
            .next_back()
            .filter(|c| matches!(c, '$' | '€' | '£'));
        let start = wrong.start - before.map_or(0, char::len_utf8);
        let end = WRITTEN
            .find_at(&output, wrong.start)
            .map_or(wrong.end, |found| found.end().max(wrong.end));
        if output[end..].starts_with(|c: char| c.is_alphanumeric()) {
            break; // "$5M", "5k": not a form this can finish
        }
        let own = amount.starts_with(['$', '€', '£']);
        let symbol = before.filter(|_| !own).map(String::from).unwrap_or_default();
        output.replace_range(start..end, &format!("{symbol}{amount}"));
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dictation::llm::numbers_supported;

    #[test]
    fn large_amounts_are_written_out() {
        for (said, want) in [
            ("a budget of five million dollars", "a budget of $5 million"),
            ("the five million dollar deal", "the $5 million deal"),
            ("two point five million dollars", "$2.5 million"),
            ("two point seventy five million", "2.75 million"),
            ("two point seven five million", "2.75 million"),
            ("two point oh five million", "2.05 million"),
            ("one hundred and twenty million euros", "€120 million"),
            ("twenty-five million users", "25 million users"),
            ("Five million people", "5 million people"),
            ("three million two hundred thousand dollars", "$3.2 million"),
            (
                "three million two hundred and fifty thousand users",
                "3.25 million users",
            ),
            ("5 million dollars", "$5 million"),
            ("$5 million dollars", "$5 million"),
            ("3.2 million pounds", "3.2 million pounds"),
            ("five hundred thousand users", "500,000 users"),
            ("a hundred thousand dollars", "$100,000"),
            ("one hundred and twenty five thousand four hundred euros", "€125,400"),
            ("twenty five hundred dollars", "$2,500"),
            ("fifteen hundred and fifty dollars", "$1,550"),
            ("the rent is eighteen hundred a month", "the rent is 1800 a month"),
            ("about twelve hundred people", "about 1200 people"),
            ("in twenty five hundred homes", "in 2500 homes"),
            ("it cost me in all eighteen hundred dollars", "it cost me in all $1,800"),
            ("between five and ten million dollars", "between $5 and $10 million"),
            ("five to ten million dollars", "$5 to $10 million"),
            ("one or two million people", "1 or 2 million people"),
            ("in 2025 five million people", "in 2025 5 million people"),
            ("on the third five million people", "on the third 5 million people"),
            (
                "one million, two million. three billion",
                "1 million, 2 million. 3 billion",
            ),
        ] {
            assert_eq!(write_out(said), want, "{said}");
            // Whatever is written has to pass the check against what was said.
            assert!(numbers_supported(want, said), "{want} <- {said}");
        }
    }

    #[test]
    fn an_amount_is_never_cut_short() {
        for (said, want) in [
            ("three million two hundred thousand five hundred dollars", "$3,200,500"),
            ("two million five hundred thousand two hundred dollars", "$2,500,200"),
            ("three million five hundred dollars", "$3,000,500"),
            ("three million fifteen hundred dollars", "$3,001,500"),
            ("three million fifty thousand dollars", "$3.05 million"),
            ("two billion three hundred million dollars", "$2.3 billion"),
            ("two billion three hundred thousand euros", "€2,000,300,000"),
            ("one billion two hundred million five hundred thousand", "1,200,500,000"),
            ("two hundred thousand and five dollars", "$200,005"),
            ("five million fifty dollars", "$5,000,050"),
            ("five hundred thousand two hundred and twenty users", "500,220 users"),
        ] {
            assert_eq!(write_out(said), want, "{said}");
            assert!(numbers_supported(want, said), "{want} <- {said}");
        }
        // Digits from the speech engine, with the rest in words.
        assert_eq!(write_out("5 million two hundred dollars"), "$5,000,200");
        assert_eq!(write_out("$500 thousand two hundred"), "$500,200");
    }

    #[test]
    fn a_number_that_starts_something_else_stays_apart() {
        for (said, want) in [
            ("we made five million one year", "we made 5 million one year"),
            (
                "five hundred thousand one time and more later",
                "500,000 one time and more later",
            ),
            (
                "between one hundred thousand and two hundred thousand",
                "between 100,000 and 200,000",
            ),
            ("five million and one hundred thousand", "5 million and 100,000"),
            ("one million, two hundred thousand", "1 million, 200,000"),
            (
                "three million dollars five hundred times",
                "$3 million five hundred times",
            ),
            ("$3 million five hundred times", "$3 million five hundred times"),
            (
                "five million twenty twenty five was the year",
                "5 million twenty twenty five was the year",
            ),
        ] {
            assert_eq!(write_out(said), want, "{said}");
        }
        // It may be one number or two: left as said, for the number check.
        for said in [
            "five million and two years later",
            "five hundred thousand and five users",
            "between five million and two hundred people",
        ] {
            assert_eq!(write_out(said), said);
        }
    }

    #[test]
    fn years_addresses_and_room_numbers_get_no_comma() {
        for (said, want) in [
            ("he was born nineteen hundred and eighty four", "he was born 1984"),
            (
                "the shop is at fifteen hundred Main Street",
                "the shop is at 1500 Main Street",
            ),
            ("room twelve hundred", "room 1200"),
            ("extension twenty one hundred", "extension 2100"),
        ] {
            assert_eq!(write_out(said), want, "{said}");
            assert!(numbers_supported(want, said), "{want} <- {said}");
        }
    }

    #[test]
    fn everything_else_stays_as_said() {
        for text in [
            "",
            "call me at five thirty and bring two hundred bucks",
            "back in nineteen hundred",
            "it was built in eighteen hundred and rebuilt after",
            "in the eighteen hundreds",
            "at nineteen hundred hours",
            "at twenty one hundred hours",
            "october twenty twenty five",
            "it costs five thousand dollars",
            "a million dollars",
            "a few million dollars",
            "a few hundred thousand people",
            "half a million dollars",
            "two and a half million dollars",
            "zero point five million dollars",
            "nineteen ninety five million",
            "millions of dollars",
            "a millionaire with five millionaires",
            "The Six Million Dollar Man",
            "between five and ten people",
            "five to ten minutes",
            "$5 million and $2,500.75",
            "café ünïcode 5 € naïve",
        ] {
            assert_eq!(write_out(text), text);
        }
    }

    #[test]
    fn a_changed_scale_is_put_back() {
        for (output, text, want) in [
            (
                "They spent $3,000 on ads.",
                "they spent $3 million on ads",
                "They spent $3 million on ads.",
            ),
            (
                "It is $1,000, and she agrees.",
                "it is $1 million and she agrees",
                "It is $1 million, and she agrees.",
            ),
            (
                "We raised $2.5 last year.",
                "we raised $2.5 million last year",
                "We raised $2.5 million last year.",
            ),
            (
                "500 users signed up.",
                "500,000 users signed up",
                "500,000 users signed up.",
            ),
            (
                "$2,000,000 for 40,000 users",
                "$2 billion for 40 million users",
                "$2 billion for 40 million users",
            ),
            (
                "It has 5 thousand views.",
                "it has 5 million views",
                "It has 5 million views.",
            ),
            // Right already, whichever way it is written.
            ("It is $5M.", "it is $5 million", "It is $5M."),
            ("It is $5,000,000.", "it is $5 million", "It is $5,000,000."),
        ] {
            let restored = restore(output.into(), text);
            assert_eq!(restored, want);
            assert!(numbers_supported(&restored, text), "{restored} <- {text}");
        }
    }

    #[test]
    fn an_amount_that_could_be_either_is_left_to_the_check() {
        for (output, text) in [
            ("From $5,000 on.", "from $5 million or $5 billion on"),
            ("It is $7,000.", "it is $5 million"),
            ("It is $5K.", "it is $5 million"),
            // Said once, written twice: the million was lost.
            ("$3,000 for 3,000 people", "$3 million for three thousand people"),
        ] {
            assert_eq!(restore(output.into(), text), output);
            assert!(!numbers_supported(output, text), "{output} <- {text}");
        }
    }

    proptest::proptest! {
        #[test]
        fn any_text_is_safe(text in "([a-z$€,. -]{0,6}|five|twenty|hundred|thousand|million|dollars|point|and|to|[0-9]{1,4}| ){0,24}") {
            let written = write_out(&text);
            // Written twice is the same as once.
            proptest::prop_assert_eq!(&write_out(&written), &written);
            restore(written, &text);
        }
    }
}
