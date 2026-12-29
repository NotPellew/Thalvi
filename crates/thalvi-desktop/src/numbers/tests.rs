//! The number formatter's rule tables and the tests over them.

use super::*;

fn language(code: &str) -> Option<Language> {
    Language::parse(code).unwrap()
}

fn in_language(text: &str, code: &str) -> String {
    format(text, language(code), &[]).text
}

fn english(text: &str) -> String {
    in_language(text, "en")
}

fn german(text: &str) -> String {
    in_language(text, "de")
}

/// The English rule table: (said, delivered). Cases that do not change say what stays.
const ENGLISH_CASES: &[(&str, &str)] = &[
    ("I have fifteen open issues.", "I have 15 open issues."),
    ("buy two terabyte drives", "buy 2 terabyte drives"),
    ("meet at three thirty", "meet at 3:30"),
    ("meet at three thirty five", "meet at 3:35"),
    ("meet at three oh five", "meet at 3:05"),
    ("version two point five", "version 2.5"),
    ("three point fourteen", "3.14"),
    ("three point fourteen a gallon", "3.14 a gallon"),
    ("two point ten", "2.10"),
    ("two point oh five", "2.05"),
    ("three point twenty-five", "3.25"),
    ("three point out", "three point out"),
    ("two point a hundred", "two point a hundred"),
    ("three point twenty thousand", "three point twenty thousand"),
    (
        "three point twenty five thousand",
        "three point twenty five thousand",
    ),
    (
        "three point fourteen fifteen",
        "three point fourteen fifteen",
    ),
    (
        "three point fourteen hundred",
        "three point fourteen hundred",
    ),
    ("two point fifteen million", "2.15 million"),
    ("twenty twenty six", "2026"),
    ("nineteen ninety", "1990"),
    ("twenty twenty", "2020"),
    ("twenty six", "26"),
    ("a hundred and five", "105"),
    ("a hundred and go", "100 and go"),
    ("a hundred and we left", "100 and we left"),
    ("two thousand and five", "2005"),
    ("two thousand and we left", "2000 and we left"),
    ("two hundred thousand and five", "200,005"),
    ("two million and three thousand", "2,003,000"),
    (
        "between one thousand and two thousand",
        "between 1000 and 2000",
    ),
    (
        "between two hundred and three hundred",
        "between 200 and 300",
    ),
    // "and" stands between two numbers when the whole number after it does not fit the first.
    (
        "between ten thousand and twenty five thousand",
        "between 10,000 and 25,000",
    ),
    (
        "between ten thousand and two hundred fifty thousand",
        "between 10,000 and 250,000",
    ),
    (
        "between one thousand and twenty five hundred",
        "between 1000 and 25 hundred",
    ),
    (
        "between one million and one point five million",
        "between 1,000,000 and 1.5 million",
    ),
    (
        "between two thousand and twenty twenty six",
        "between 2000 and 2026",
    ),
    ("two thousand and three thirty", "2000 and 3:30"),
    ("two thousand and three four five", "2000 and 345"),
    ("one hundred", "100"),
    ("one thousand two hundred", "1200"),
    ("twelve thousand five hundred", "12,500"),
    ("one two three four", "1234"),
    ("fifteen percent", "15%"),
    ("fifteen percent, then stop", "15%, then stop"),
    ("five pm", "5 pm"),
    ("zero", "0"),
    ("two drives", "2 drives"),
    ("one drive", "one drive"),
    ("text (two) and [three].", "text (2) and [3]."),
    // Kept as words: pronouns, idioms and ordinals.
    ("the other one", "the other one"),
    ("one of them", "one of them"),
    ("no one", "no one"),
    ("someone", "someone"),
    ("one day", "one day"),
    ("I have one", "I have one"),
    ("the second one", "the second one"),
    ("at once", "at once"),
    ("a couple", "a couple"),
    ("first of all", "first of all"),
    ("the fifteenth", "the fifteenth"),
    ("half past three", "half past three"),
    ("quarter to three", "quarter to three"),
    // A hyphenated cardinal is one number; a hyphenated or multiword ordinal stays words.
    ("twenty-two drives", "22 drives"),
    ("twenty-three", "23"),
    ("twenty second", "twenty second"),
    ("twenty-second", "twenty-second"),
    ("the twenty second of May", "the twenty second of May"),
    ("twenty seconds", "20 seconds"),
    // A pronoun or determiner "one" stays a word, whatever follows it.
    ("the other one is enough", "the other one is enough"),
    ("no one knows", "no one knows"),
    ("a different one is fine", "a different one is fine"),
    (
        "the thinking one, then the fast one",
        "the thinking one, then the fast one",
    ),
    ("one thing I noticed", "one thing I noticed"),
    ("this one and that one", "this one and that one"),
    ("which one do you mean", "which one do you mean"),
    ("One thing first.", "One thing first."),
    ("I talked to one person", "I talked to one person"),
    ("give one to a friend", "give one to a friend"),
    ("Give one to 2FA support.", "Give one to 2FA support."),
    ("Office hours are one to 2pm.", "Office hours are 1 to 2pm."),
    ("Send Cybrex2 to one person.", "Send Cybrex2 to one person."),
    (
        "Use the larger one. To 2 places.",
        "Use the larger one. To 2 places.",
    ),
    ("Pick two. To one friend.", "Pick 2. To one friend."),
    (
        "Who did you give one to? Two people.",
        "Who did you give one to? 2 people.",
    ),
    (
        "What did you add two to? One of them.",
        "What did you add 2 to? One of them.",
    ),
    ("quarter to one", "quarter to one"),
    // "one" still takes digits in a longer number, a range or before a unit.
    ("version one point five", "version 1.5"),
    ("about one to three billion", "about 1 to 3,000,000,000"),
    ("meet at one thirty", "meet at 1:30"),
    ("one percent", "1%"),
    ("twenty one", "21"),
    ("one to two pages", "1 to 2 pages"),
    ("one pm", "1 pm"),
    ("three to one odds", "3 to 1 odds"),
    ("one or two", "one or 2"),
    ("one to a hundred pages", "1 to 100 pages"),
    ("one to 2 pages", "1 to 2 pages"),
    ("two hundred to one odds", "200 to 1 odds"),
    ("from 2 to one", "from 2 to 1"),
];

/// The German rule table: (said, delivered).
const GERMAN_CASES: &[(&str, &str)] = &[
    (
        "Ich habe fünfzehn offene Tickets.",
        "Ich habe 15 offene Tickets.",
    ),
    ("zwei Komma fünf", "2,5"),
    ("drei Komma fünf eine Woche", "3,5 eine Woche"),
    ("drei Komma vierzehn", "3,14"),
    ("drei Komma 141", "3,141"),
    ("drei Komma eins-vier-eins", "3,141"),
    ("drei Komma fünfhundert", "drei Komma fünfhundert"),
    ("drei Komma fünfhundert zwei", "drei Komma fünfhundert zwei"),
    ("eine Million zwei Komma 125", "1.000.000 2,125"),
    (
        "eine Million zwei Komma fünfhundert",
        "1.000.000 zwei Komma fünfhundert",
    ),
    ("drei Uhr dreißig", "3:30 Uhr"),
    // DIN 5008 clock times: colon, two-digit minutes and "Uhr" after them.
    ("um drei Uhr dreißig", "um 3:30 Uhr"),
    ("um vierzehn Uhr dreißig", "um 14:30 Uhr"),
    ("neun Uhr fünf", "9:05 Uhr"),
    ("um ein Uhr dreißig", "um 1:30 Uhr"),
    ("null Uhr fünfzehn", "0:15 Uhr"),
    ("um vierzehn Uhr", "um 14 Uhr"),
    ("um ein Uhr", "um 1 Uhr"),
    ("um zwei Uhr einundzwanzig", "um 2:21 Uhr"),
    ("eine Uhr zwanzig Euro", "eine Uhr 20 Euro"),
    ("um drei Uhr eine Stunde", "um 3 Uhr eine Stunde"),
    ("drei Uhr eins", "3:01 Uhr"),
    // A recognizer may write some numbers of the phrase as digits.
    (
        "Wir treffen uns um 9 Uhr fünf.",
        "Wir treffen uns um 9:05 Uhr.",
    ),
    ("um neun Uhr 5", "um 9:05 Uhr"),
    ("um 14 Uhr 30", "um 14 Uhr 30"),
    ("um 9 Uhr", "um 9 Uhr"),
    ("um 9 Uhr 75", "um 9 Uhr 75"),
    (
        "Neue Version drei Punkt 10 Punkt eins.",
        "Neue Version 3.10.1.",
    ),
    ("Ubuntu vierundzwanzig Punkt 04", "Ubuntu 24.04"),
    ("Ubuntu 24 Punkt 04", "Ubuntu 24 Punkt 04"),
    ("Version 2.5 Punkt eins", "Version 2.5 Punkt eins"),
    ("Cybrex2 Punkt eins", "Cybrex2 Punkt eins"),
    ("5 Prozent", "5 Prozent"),
    ("um neun Uhr 5G bleibt", "um 9 Uhr 5G bleibt"),
    ("Version drei Punkt 10-12", "Version 3 Punkt 10-12"),
    ("Version eins Punkt neun-null", "Version 1.90"),
    ("um 9 Uhr fünf MEZ", "um 9:05 Uhr MEZ"),
    (
        "Version drei Punkt 10 Punkt eins Beta",
        "Version 3.10.1 Beta",
    ),
    // A number before "Prozent" is a percentage, not the minute.
    ("ab 9 Uhr fünf Prozent Rabatt", "ab 9 Uhr 5 % Rabatt"),
    ("ab neun Uhr fünf Prozent Rabatt", "ab 9 Uhr 5 % Rabatt"),
    // Versions are written with points.
    ("Version zwei Punkt vier", "Version 2.4"),
    ("Version drei Punkt zehn Punkt eins", "Version 3.10.1"),
    ("Version eins Punkt zwei", "Version 1.2"),
    (
        "Version neun Punkt einundzwanzig Punkt zwei",
        "Version 9.21.2",
    ),
    ("um drei Punkt.", "um 3 Punkt."),
    ("Punkt drei Uhr", "Punkt 3 Uhr"),
    // An estimate of two small numbers stays words; two digits are never joined.
    ("in zwei, drei Tagen", "in zwei, drei Tagen"),
    ("in zwei drei Tagen", "in zwei drei Tagen"),
    ("zwei oder drei Tage", "zwei oder drei Tage"),
    ("ein, zwei Tage", "ein, zwei Tage"),
    ("zehn, zwölf Leute", "zehn, zwölf Leute"),
    ("zwei, zwanzig Leute", "2, 20 Leute"),
    ("null oder zwei Treffer", "null oder zwei Treffer"),
    ("elf , zwölf Leute", "elf , zwölf Leute"),
    // Only two numbers that stand alone are an estimate.
    ("zwei oder drei Prozent", "zwei oder drei Prozent"),
    ("ein oder zwei Prozent", "ein oder zwei Prozent"),
    ("Seite zwei, drei und vier", "Seite 2, 3 und 4"),
    ("zwei, drei, vier Tage", "2, 3, 4 Tage"),
    ("vier sieben eins eins, zwei Tage", "4711, 2 Tage"),
    ("vier sieben eins eins", "4711"),
    ("vier sieben eins eine Frage", "471 eine Frage"),
    ("ein-zwei Tage", "ein-zwei Tage"),
    ("sieben-fünf", "75"),
    ("zweitausendsechsundzwanzig", "2026"),
    ("fünfzehn Prozent", "15 %"),
    ("zwei Laufwerke", "2 Laufwerke"),
    ("dreihundertfünfzig", "350"),
    ("einundzwanzig", "21"),
    ("eintausend", "1000"),
    ("zwölftausendfünfhundert", "12.500"),
    ("eins zwei drei", "123"),
    // A whole number before a scale word is one number, with smaller parts after it.
    ("zwei Millionen Euro", "2.000.000 Euro"),
    ("eine Million Euro", "1.000.000 Euro"),
    ("eine Milliarde Euro", "1.000.000.000 Euro"),
    ("drei Milliarden", "3.000.000.000"),
    ("zwei Millionen dreihunderttausend", "2.300.000"),
    ("drei Milliarden zwei Millionen", "3.002.000.000"),
    // A decimal keeps the scale word after it, as do digits the recognizer wrote, and a scale
    // word with no number before it stays a word.
    ("eins Komma fünf", "1,5"),
    ("eins Komma fünf Millionen", "1,5 Millionen"),
    ("ein Komma fünf Millionen", "1,5 Millionen"),
    ("zwei Komma fünfundzwanzig Millionen", "2,25 Millionen"),
    ("zwei Komma null fünf Millionen", "2,05 Millionen"),
    (
        "zwei Millionen vier Komma fünfundzwanzig Prozent",
        "2.000.000 4,25 Prozent",
    ),
    ("zwei Millionen null Fehler", "2.000.000 0 Fehler"),
    ("zwei oder drei Millionen", "zwei oder drei Millionen"),
    ("ein Komma eine Million", "ein Komma 1.000.000"),
    // An article before "Komma" is about the punctuation mark, not a decimal.
    ("Füge ein Komma ein.", "Füge ein Komma ein."),
    (
        "Da fehlt ein Komma eine Zeile tiefer.",
        "Da fehlt ein Komma eine Zeile tiefer.",
    ),
    (
        "mit einem Komma zwei Millionen",
        "mit einem Komma 2.000.000",
    ),
    ("2 Millionen", "2 Millionen"),
    ("Millionen von Menschen", "Millionen von Menschen"),
    // A repeated scale word starts a new number, not a wrong sum.
    ("zwei Millionen drei Millionen", "2.000.000 3.000.000"),
    // An article after the scale word starts a new phrase, unless a scale word follows it.
    ("für zwei Millionen ein Haus", "für 2.000.000 ein Haus"),
    (
        "Wir haben für eine Million eine Wohnung verkauft.",
        "Wir haben für 1.000.000 eine Wohnung verkauft.",
    ),
    (
        "Er schuldet drei Millionen einer Bank.",
        "Er schuldet 3.000.000 einer Bank.",
    ),
    (
        "Für drei Millionen eine neue Halle bauen.",
        "Für 3.000.000 eine neue Halle bauen.",
    ),
    ("drei Milliarden eine Million", "3.001.000.000"),
    // One part without a scale word completes the number, and a compound the recognizer split
    // at "tausend" still reads as one number.
    (
        "zwei Millionen dreihunderttausend vierhunderttausend",
        "2.300.000 400.000",
    ),
    // A percentage, decimal, clock time or version said after the amount is a number of its own.
    (
        "bei einer Million fünf Prozent Provision",
        "bei 1.000.000 5 % Provision",
    ),
    (
        "für zwei Millionen vier Komma zwei Prozent Zinsen",
        "für 2.000.000 4,2 Prozent Zinsen",
    ),
    (
        "zwei Millionen dreihunderttausend fünf Prozent Zinsen",
        "2.300.000 5 % Zinsen",
    ),
    (
        "bei zwei Millionen zehn Uhr morgens",
        "bei 2.000.000 10 Uhr morgens",
    ),
    ("für zwei Millionen drei Punkt vier", "für 2.000.000 3.4"),
    // Thousands before such a word, or a "Komma" that starts no decimal, stay in the amount.
    (
        "zwei Millionen dreihunderttausend Komma fünf",
        "2.300.000 Komma 5",
    ),
    ("zwei Millionen fünf Komma dann", "2.000.005 Komma dann"),
    // An amount after a full hour is not its minute.
    ("um neun Uhr zwei Millionen Euro", "um 9 Uhr 2.000.000 Euro"),
    ("zwei Millionen fünf sechs", "2.000.005 6"),
    ("zwei Millionen dreihundert tausend", "2.300.000"),
    ("eine Million zweihundert tausend Euro", "1.200.000 Euro"),
    // Kept as words: pronouns, articles, ordinals and fractions.
    ("ein Laufwerk", "ein Laufwerk"),
    ("einer von ihnen", "einer von ihnen"),
    ("eine Frage", "eine Frage"),
    ("erste", "erste"),
    ("fünfzehnte", "fünfzehnte"),
    ("zweieinhalb", "zweieinhalb"),
    ("halb drei", "halb drei"),
    ("Viertel nach drei", "Viertel nach drei"),
    ("gegen fünf Uhr", "gegen fünf Uhr"),
    ("vor fünf. 2026 geht es los", "vor fünf. 2026 geht es los"),
    ("fünf nach neun. 10:30 Uhr", "fünf nach neun. 10:30 Uhr"),
    ("fünf vor drei", "fünf vor drei"),
    ("zehn nach acht", "zehn nach acht"),
    ("fünf vor halb drei", "fünf vor halb drei"),
    ("fünf Minuten vor drei", "5 Minuten vor drei"),
    ("vor fünfzehn Minuten", "vor 15 Minuten"),
    ("nach fünf Stunden", "nach 5 Stunden"),
    ("nach drei Tagen", "nach 3 Tagen"),
    (
        "Es ist fünf vor drei geht es los.",
        "Es ist fünf vor drei geht es los.",
    ),
    (
        "Erst danach. Fünf vor drei geht es los.",
        "Erst danach. Fünf vor drei geht es los.",
    ),
    ("zehn nach acht fahren wir", "zehn nach acht fahren wir"),
    (
        "Wir treffen uns Punkt fünf vor zwölf am Bahnhof.",
        "Wir treffen uns Punkt fünf vor zwölf am Bahnhof.",
    ),
    (
        "Die Note ging von eins nach drei Komma fünf.",
        "Die Note ging von eins nach 3,5.",
    ),
    (
        "Wir spielen fünf gegen fünf auf dem Platz.",
        "Wir spielen 5 gegen 5 auf dem Platz.",
    ),
    ("zehn nach fünfzig Jahren", "10 nach 50 Jahren"),
    ("fünf vor hundert Leuten", "5 vor 100 Leuten"),
    ("Es waren 40 vor zwei Jahren.", "Es waren 40 vor 2 Jahren."),
    (
        "Er stieg auf zwei Komma fünf nach drei Stunden.",
        "Er stieg auf 2,5 nach 3 Stunden.",
    ),
    (
        "Er stieg auf zwei Punkt fünf nach drei Stunden.",
        "Er stieg auf 2.5 nach 3 Stunden.",
    ),
];

#[test]
fn english_and_german_number_words_become_digits_as_the_rules_say() {
    for (language, convert, cases) in [
        (
            "English",
            english as fn(&str) -> String,
            ENGLISH_CASES.to_vec(),
        ),
        ("German", german, GERMAN_CASES.to_vec()),
    ] {
        for (said, expected) in cases {
            assert_eq!(convert(said), expected, "{language}: {said}");
        }
    }
}

#[test]
fn text_in_another_language_is_left_alone_unless_unknown_text_is_plain_english() {
    let unchanged = [("dos tres", "es"), ("dos tres", "fr"), ("fünfzehn", "es")];
    for (said, code) in unchanged {
        assert_eq!(in_language(said, code), said, "{said} in {code}");
    }
    // No hint: ASCII only is English; anything else could be another language.
    assert_eq!(format("dos tres", None, &[]).text, "dos tres");
    assert_eq!(format("I have fifteen", None, &[]).text, "I have 15");
    assert_eq!(
        format("Año dos mil veintiséis", None, &[]).text,
        "Año dos mil veintiséis"
    );
}

#[test]
fn a_word_list_token_is_never_changed() {
    let words = ["Cybrex2".to_owned(), "four terabyte".to_owned()];
    assert_eq!(
        format("Cybrex2 two drives", language("en"), &words).text,
        "Cybrex2 2 drives"
    );
    assert_eq!(
        format("four terabyte two", language("en"), &words).text,
        "four terabyte 2"
    );
    assert_eq!(format("three four", language("en"), &words).text, "3 four");
    let house = ["Haus Drei".to_owned()];
    assert_eq!(
        format("Haus Drei, vier Mieter", language("de"), &house).text,
        "Haus Drei, 4 Mieter"
    );
}

#[test]
fn formatting_a_formatted_text_changes_nothing_and_counts_only_what_it_rewrites() {
    let counted = format("fifteen percent and two drives", language("en"), &[]);
    assert_eq!(counted.text, "15% and 2 drives");
    assert_eq!(counted.rewritten, 2);
    for &(_, formatted) in ENGLISH_CASES {
        let again = format(formatted, language("en"), &[]);
        assert_eq!(again.text, formatted, "{formatted}");
        assert_eq!(again.rewritten, 0, "{formatted}");
    }
    for &(_, formatted) in GERMAN_CASES {
        let again = format(formatted, language("de"), &[]);
        assert_eq!(again.text, formatted, "{formatted}");
        assert_eq!(again.rewritten, 0, "{formatted}");
    }
}

#[test]
fn a_long_digit_run_become_one_number_and_a_plain_paragraph_is_left_alone() {
    let digits = [
        "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine",
    ];
    let said: Vec<&str> = (0..40).map(|index| digits[index % 10]).collect();
    let expected: String = (0..40)
        .map(|index| char::from_digit(index % 10, 10).unwrap())
        .collect();
    assert_eq!(english(&said.join(" ")), expected);

    let paragraph = "the quick brown fox jumps over a lazy dog ".repeat(400);
    assert_eq!(english(&paragraph), paragraph);
}
