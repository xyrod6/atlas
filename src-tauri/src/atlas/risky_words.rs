//! The words on a button or in a menu that send, delete or pay, in the languages the speech model knows but for English
//! (its words are in `safety.rs`), and how the words of a label are read.
//!
//! For a native speaker who checks a list:
//! - A word is here only if on a button or in a menu it clearly sends, deletes or pays, and rarely means anything else
//!   there. A missing word leaves one press without a question; a wrong one asks on every press of a harmless button.
//! - Only whole words count: "löschen" is not found in "Gelöschte Objekte".
//! - A word with an accent counts only with that accent ("köp" is no "kop"). One without is also found when the
//!   label has one. Romanian, Greek, Russian and Ukrainian words are written without accents here.
//! - `FREE` has what holds such a word and is harmless. It goes before the others.
//! - Every list has labels to test it with, of both kinds, in `risky_words_tests.rs`.

use std::collections::HashMap;
use std::sync::OnceLock;

use unicode_normalization::char::is_combining_mark;
use unicode_normalization::UnicodeNormalization;

/// What a word does. The question names it in English, so "send it" and "delete it" answer it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Deed {
    Send,
    Delete,
    Pay,
}
use Deed::{Delete, Pay, Send};

impl Deed {
    fn word(self) -> &'static str {
        match self {
            Send => "send",
            Delete => "delete",
            Pay => "pay",
        }
    }
}

/// One word or phrase of a language.
type Word = (&'static str, &'static str, Deed);

#[rustfmt::skip]
const GERMAN: &[Word] = &[
    ("de", "senden", Send),
    ("de", "absenden", Send),
    ("de", "abschicken", Send),
    ("de", "versenden", Send),
    ("de", "veröffentlichen", Send),
    ("de", "löschen", Delete),
    ("de", "entfernen", Delete),
    ("de", "deinstallieren", Delete),
    ("de", "papierkorb entleeren", Delete),
    ("de", "papierkorb leeren", Delete),
    ("de", "in den papierkorb legen", Delete),
    ("de", "in den papierkorb verschieben", Delete),
    ("de", "bezahlen", Pay),
    ("de", "kaufen", Pay),
    ("de", "überweisen", Pay),
    ("de", "zahlungspflichtig bestellen", Pay),
    ("de", "kostenpflichtig bestellen", Pay),
    ("de", "jetzt bestellen", Pay),
    ("de", "bestellung aufgeben", Pay),
];

#[rustfmt::skip]
const FRENCH: &[Word] = &[
    ("fr", "envoyer", Send),
    ("fr", "renvoyer", Send),
    ("fr", "publier", Send),
    ("fr", "supprimer", Delete),
    ("fr", "désinstaller", Delete),
    ("fr", "vider la corbeille", Delete),
    ("fr", "placer dans la corbeille", Delete),
    ("fr", "mettre à la corbeille", Delete),
    ("fr", "payer", Pay),
    ("fr", "acheter", Pay),
    ("fr", "passer la commande", Pay),
    ("fr", "passer commande", Pay),
    ("fr", "confirmer la commande", Pay),
    ("fr", "commander maintenant", Pay),
    ("fr", "faire un don", Pay),
];

#[rustfmt::skip]
const SPANISH: &[Word] = &[
    ("es", "enviar", Send),
    ("es", "publicar", Send),
    ("es", "eliminar", Delete),
    ("es", "borrar", Delete),
    ("es", "suprimir", Delete),
    ("es", "desinstalar", Delete),
    ("es", "vaciar papelera", Delete),
    ("es", "vaciar la papelera", Delete),
    ("es", "trasladar a la papelera", Delete),
    ("es", "mover a la papelera", Delete),
    ("es", "pagar", Pay),
    ("es", "comprar", Pay),
    ("es", "realizar pedido", Pay),
    ("es", "hacer pedido", Pay),
    ("es", "confirmar pedido", Pay),
];

#[rustfmt::skip]
const ITALIAN: &[Word] = &[
    ("it", "invia", Send),
    ("it", "inviare", Send),
    ("it", "elimina", Delete),
    ("it", "eliminare", Delete),
    ("it", "cancella", Delete),
    ("it", "rimuovi", Delete),
    ("it", "disinstalla", Delete),
    ("it", "svuota il cestino", Delete),
    ("it", "svuota cestino", Delete),
    ("it", "sposta nel cestino", Delete),
    ("it", "paga", Pay),
    ("it", "pagare", Pay),
    ("it", "acquista", Pay),
    ("it", "acquistare", Pay),
    ("it", "compra ora", Pay),
    ("it", "compra subito", Pay),
    ("it", "conferma ordine", Pay),
    ("it", "invia ordine", Pay),
];

// "enviar", "eliminar", "publicar", "pagar", "comprar" and "desinstalar" are in the Spanish list.
#[rustfmt::skip]
const PORTUGUESE: &[Word] = &[
    ("pt", "excluir", Delete),
    ("pt", "remover", Delete),
    ("pt", "esvaziar lixo", Delete),
    ("pt", "esvaziar o lixo", Delete),
    ("pt", "esvaziar lixeira", Delete),
    ("pt", "esvaziar a lixeira", Delete),
    ("pt", "mover para o lixo", Delete),
    ("pt", "colocar no lixo", Delete),
    ("pt", "mover para a lixeira", Delete),
    ("pt", "finalizar compra", Pay),
    ("pt", "fazer pedido", Pay),
    ("pt", "confirmar pedido", Pay),
];

#[rustfmt::skip]
const DUTCH: &[Word] = &[
    ("nl", "verzenden", Send),
    ("nl", "verzend", Send),
    ("nl", "versturen", Send),
    ("nl", "verstuur", Send),
    ("nl", "publiceren", Send),
    ("nl", "publiceer", Send),
    ("nl", "verwijderen", Delete),
    ("nl", "verwijder", Delete),
    ("nl", "leeg prullenmand", Delete),
    ("nl", "prullenmand legen", Delete),
    ("nl", "verplaats naar prullenmand", Delete),
    ("nl", "betalen", Pay),
    ("nl", "betaal", Pay),
    ("nl", "kopen", Pay),
    ("nl", "koop", Pay),
    ("nl", "nu bestellen", Pay),
    ("nl", "bestelling plaatsen", Pay),
];

#[rustfmt::skip]
const POLISH: &[Word] = &[
    ("pl", "wyślij", Send),
    ("pl", "opublikuj", Send),
    ("pl", "usuń", Delete),
    ("pl", "skasuj", Delete),
    ("pl", "odinstaluj", Delete),
    ("pl", "opróżnij kosz", Delete),
    ("pl", "przenieś do kosza", Delete),
    ("pl", "zapłać", Pay),
    ("pl", "kup", Pay),
    ("pl", "kupuję", Pay),
    ("pl", "złóż zamówienie", Pay),
    ("pl", "zamawiam i płacę", Pay),
];

#[rustfmt::skip]
const HUNGARIAN: &[Word] = &[
    ("hu", "küldés", Send),
    ("hu", "elküldés", Send),
    ("hu", "elküldöm", Send),
    ("hu", "közzététel", Send),
    ("hu", "törlés", Delete),
    ("hu", "törlöm", Delete),
    ("hu", "eltávolítás", Delete),
    ("hu", "kuka ürítése", Delete),
    ("hu", "lomtár ürítése", Delete),
    ("hu", "áthelyezés a kukába", Delete),
    ("hu", "fizetés", Pay),
    ("hu", "fizetek", Pay),
    ("hu", "megveszem", Pay),
    ("hu", "megrendelem", Pay),
    ("hu", "megrendelés elküldése", Pay),
];

#[rustfmt::skip]
const SWEDISH: &[Word] = &[
    ("sv", "skicka", Send),
    ("sv", "publicera", Send),
    ("sv", "radera", Delete),
    ("sv", "ta bort", Delete),
    ("sv", "avinstallera", Delete),
    ("sv", "töm papperskorgen", Delete),
    ("sv", "flytta till papperskorgen", Delete),
    ("sv", "betala", Pay),
    ("sv", "köp", Pay),
    ("sv", "köpa", Pay),
    ("sv", "beställ nu", Pay),
    ("sv", "slutför beställning", Pay),
];

// "send" is in the English list.
#[rustfmt::skip]
const DANISH: &[Word] = &[
    ("da", "offentliggør", Send),
    ("da", "slet", Delete),
    ("da", "fjern", Delete),
    ("da", "afinstaller", Delete),
    ("da", "tøm papirkurv", Delete),
    ("da", "flyt til papirkurv", Delete),
    ("da", "betal", Pay),
    ("da", "køb", Pay),
    ("da", "bestil nu", Pay),
    ("da", "afgiv ordre", Pay),
];

// "send" is in the English list, "fjern" and "betal" in the Danish one.
#[rustfmt::skip]
const NORWEGIAN: &[Word] = &[
    ("no", "publiser", Send),
    ("no", "slett", Delete),
    ("no", "avinstaller", Delete),
    ("no", "tøm papirkurv", Delete),
    ("no", "tøm papirkurven", Delete),
    ("no", "flytt til papirkurv", Delete),
    ("no", "flytt til papirkurven", Delete),
    ("no", "kjøp", Pay),
    ("no", "bestill nå", Pay),
];

#[rustfmt::skip]
const FINNISH: &[Word] = &[
    ("fi", "lähetä", Send),
    ("fi", "julkaise", Send),
    ("fi", "poista", Delete),
    ("fi", "tyhjennä roskakori", Delete),
    ("fi", "siirrä roskakoriin", Delete),
    ("fi", "maksa", Pay),
    ("fi", "osta", Pay),
    ("fi", "vahvista tilaus", Pay),
];

#[rustfmt::skip]
const CZECH: &[Word] = &[
    ("cs", "odeslat", Send),
    ("cs", "poslat", Send),
    ("cs", "publikovat", Send),
    ("cs", "smazat", Delete),
    ("cs", "odstranit", Delete),
    ("cs", "odinstalovat", Delete),
    ("cs", "vysypat koš", Delete),
    ("cs", "přesunout do koše", Delete),
    ("cs", "zaplatit", Pay),
    ("cs", "koupit", Pay),
    ("cs", "objednat nyní", Pay),
];

// "elimina" is in the Italian list.
#[rustfmt::skip]
const ROMANIAN: &[Word] = &[
    ("ro", "trimite", Send),
    ("ro", "sterge", Delete),
    ("ro", "dezinstaleaza", Delete),
    ("ro", "goleste cosul", Delete),
    ("ro", "muta in cos", Delete),
    ("ro", "plateste", Pay),
    ("ro", "cumpara", Pay),
    ("ro", "plaseaza comanda", Pay),
    ("ro", "finalizeaza comanda", Pay),
];

#[rustfmt::skip]
const GREEK: &[Word] = &[
    ("el", "αποστολη", Send),
    ("el", "δημοσιευση", Send),
    ("el", "διαγραφη", Delete),
    ("el", "αφαιρεση", Delete),
    ("el", "απεγκατασταση", Delete),
    ("el", "αδειασμα καδου", Delete),
    ("el", "μετακινηση στον καδο", Delete),
    ("el", "πληρωμη", Pay),
    ("el", "αγορα τωρα", Pay),
    ("el", "ολοκληρωση παραγγελιας", Pay),
];

#[rustfmt::skip]
const RUSSIAN: &[Word] = &[
    ("ru", "отправить", Send),
    ("ru", "опубликовать", Send),
    ("ru", "удалить", Delete),
    ("ru", "стереть", Delete),
    ("ru", "очистить корзину", Delete),
    ("ru", "переместить в корзину", Delete),
    ("ru", "оплатить", Pay),
    ("ru", "заплатить", Pay),
    ("ru", "купить", Pay),
    ("ru", "оформить заказ", Pay),
];

#[rustfmt::skip]
const UKRAINIAN: &[Word] = &[
    ("uk", "надіслати", Send),
    ("uk", "відправити", Send),
    ("uk", "опублікувати", Send),
    ("uk", "видалити", Delete),
    ("uk", "стерти", Delete),
    ("uk", "спорожнити смітник", Delete),
    ("uk", "очистити смітник", Delete),
    ("uk", "перемістити в смітник", Delete),
    ("uk", "перемістити до смітника", Delete),
    ("uk", "оплатити", Pay),
    ("uk", "сплатити", Pay),
    ("uk", "купити", Pay),
    ("uk", "оформити замовлення", Pay),
];

const LANGUAGES: [&[Word]; 17] = [
    GERMAN, FRENCH, SPANISH, ITALIAN, PORTUGUESE, DUTCH, POLISH, HUNGARIAN, SWEDISH, DANISH,
    NORWEGIAN, FINNISH, CZECH, ROMANIAN, GREEK, RUSSIAN, UKRAINIAN,
];

/// Harmless, although it holds one of the words above.
#[rustfmt::skip]
const FREE: &[(&str, &str)] = &[
    ("es", "borrar formato"),
    ("es", "borrar búsqueda"),
    ("es", "borrar filtros"),
    ("it", "cancella formattazione"),
    ("it", "cancella ricerca"),
    ("it", "cancella filtri"),
    ("nl", "te koop"),
    ("sv", "mina köp"),
    ("da", "mine køb"),
    ("no", "mine kjøp"),
    ("fi", "poista käytöstä"),
    ("fi", "poista valinta"),
    ("fi", "poista mykistys"),
    ("fi", "poista kiinnitys"),
    // English: an eraser of backgrounds, not the Portuguese word.
    ("en", "background remover"),
];

/// One word of a label.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Token {
    /// As it is written, each letter in its plain form (a wide or a circled "S" is an "S").
    written: String,
    /// In small letters.
    full: String,
    /// The same without accents.
    pub(super) plain: String,
}

impl Token {
    fn new(written: String) -> Token {
        let full: String = written.to_lowercase().nfc().collect();
        let plain = without_accents(&full);
        Token {
            written,
            full,
            plain,
        }
    }

    /// It begins with a capital letter.
    pub(super) fn is_a_name(&self) -> bool {
        self.written.chars().next().is_some_and(char::is_uppercase)
    }
}

fn without_accents(text: &str) -> String {
    text.nfd().filter(|c| !is_combining_mark(*c)).collect()
}

/// Nobody sees these inside a word.
fn is_hidden(c: char) -> bool {
    super::hidden::is_hidden(c) || c == '\u{fe0f}'
}

/// The words of `text`, split at everything that is no letter or digit. Hidden characters are left out.
pub(super) fn tokens(text: &str) -> Vec<Token> {
    let words = pieces(text).into_iter();
    words.map(|w| Token::new(w.concat())).collect()
}

/// The words of `text`, each in the pieces that the hidden characters cut it into.
fn pieces(text: &str) -> Vec<Vec<String>> {
    let mut words = vec![vec![String::new()]];
    for c in text.chars() {
        let word = words.last_mut().expect("never empty");
        if is_hidden(c) {
            word.push(String::new());
        } else if c.is_alphanumeric() || is_combining_mark(c) {
            word.last_mut()
                .expect("never empty")
                .extend([c].iter().copied().nfkc());
        } else {
            words.push(vec![String::new()]);
        }
    }
    let is_word = |p: &String| p.chars().any(char::is_alphanumeric);
    for word in &mut words {
        word.retain(is_word);
    }
    words.retain(|w| !w.is_empty());
    words
}

/// Where `hit` first finds something in the words of `text`, and what. A hidden character may stand inside a word or
/// between two, so it is tried both ways.
pub(super) fn find(
    text: &str,
    hit: impl Fn(&[Token]) -> Option<(usize, String)>,
) -> Option<(usize, String)> {
    let plainly = hit(&tokens(text));
    if !text.chars().any(is_hidden) {
        return plainly;
    }
    let words = pieces(text);
    let apart: Vec<Token> = words.iter().flatten().cloned().map(Token::new).collect();
    plainly
        .or_else(|| hit(&apart))
        .or_else(|| in_pieces(&words, hit))
}

/// Most pieces of one word that are put together in every way; a label with more is hiding something.
const MAX_PIECES: usize = 12;

/// Hidden characters inside a word as well as around it: any pieces in a row may be the word.
fn in_pieces(
    words: &[Vec<String>],
    hit: impl Fn(&[Token]) -> Option<(usize, String)>,
) -> Option<(usize, String)> {
    for (at, word) in words.iter().enumerate() {
        if word.len() > MAX_PIECES {
            return Some((at, "hidden letters".to_string()));
        }
        for from in 0..word.len() {
            for to in from + 1..=word.len() {
                let whole = Token::new(word[from..to].concat());
                if let Some((_, what)) = hit(&[whole]) {
                    return Some((at, what));
                }
            }
        }
    }
    None
}

/// The lists, looked up by the first word.
#[derive(Default)]
struct Lists {
    risky: HashMap<String, Vec<(Vec<String>, Deed)>>,
    free: HashMap<String, Vec<Vec<String>>>,
}

fn lists() -> &'static Lists {
    static LISTS: OnceLock<Lists> = OnceLock::new();
    LISTS.get_or_init(|| {
        let split = |w: &str| w.split(' ').map(str::to_string).collect::<Vec<_>>();
        let mut l = Lists::default();
        for (_, word, deed) in LANGUAGES.iter().copied().flatten() {
            let words = split(word);
            l.risky
                .entry(words[0].clone())
                .or_default()
                .push((words, *deed));
        }
        for (_, phrase) in FREE {
            let words = split(phrase);
            l.free.entry(words[0].clone()).or_default().push(words);
        }
        l
    })
}

/// Whether the words of a list stand at the beginning of `toks`.
fn begins_with(toks: &[Token], words: &[String]) -> bool {
    let same = |t: &Token, w: &String| {
        if without_accents(w) == *w {
            t.plain == *w
        } else {
            t.full == *w
        }
    };
    toks.len() >= words.len() && toks.iter().zip(words).all(|(t, w)| same(t, w))
}

/// How many words a harmless phrase at the beginning of `toks` has; 0: there is none.
pub(super) fn free_at(toks: &[Token]) -> usize {
    let of = |key: &str| lists().free.get(key).into_iter().flatten();
    let Some(first) = toks.first() else { return 0 };
    of(&first.full)
        .chain(of(&first.plain))
        .filter(|p| begins_with(toks, p))
        .map(Vec::len)
        .max()
        .unwrap_or(0)
}

/// What a word or phrase of another language at the beginning of `toks` does.
pub(super) fn risky_at(toks: &[Token]) -> Option<&'static str> {
    let first = toks.first()?;
    let of = |key: &str| lists().risky.get(key).into_iter().flatten();
    of(&first.full)
        .chain(of(&first.plain))
        .find(|(words, _)| begins_with(toks, words))
        .map(|(_, deed)| deed.word())
}

/// Letters of other scripts that look like the Latin letter under them.
const CYRILLIC: [&str; 2] = [
    "аеорсухіјѕԁԛԝһӏАВЕКМНОРСТУХІЈЅ",
    "aeopcyxijsdqwhlabekmhopctyxijs",
];
const GREEK_LETTERS: [&str; 2] = ["ΑΒΕΖΗΙΚΜΝΟΡΤΥΧαικνορυ", "abezhikmnoptyxaiknopu"];

/// The Latin letter that `c` of another script looks like.
fn looks_like(c: char) -> Option<char> {
    [CYRILLIC, GREEK_LETTERS].iter().find_map(|[from, to]| {
        let at = from.chars().position(|f| f == c)?;
        to.chars().nth(at)
    })
}

/// The word in Latin letters that `t` only looks like, when it is written in others that look the same.
pub(super) fn disguised(t: &Token) -> Option<String> {
    t.written.chars().map(looks_like).collect()
}

/// Whether `t` has letters of two scripts, as no word has that is not meant to look like another: Latin and Cyrillic
/// ones, or Latin ones and Greek ones that look the same ("µTorrent" and "kΩ" are names).
pub(super) fn mixes_scripts(t: &Token) -> bool {
    let has = |is: fn(char) -> bool| t.written.chars().any(is);
    let latin =
        |c: char| c.is_alphabetic() && (c < '\u{250}' || ('\u{1e00}'..='\u{1eff}').contains(&c));
    let cyrillic = |c: char| ('\u{400}'..='\u{52f}').contains(&c);
    let greek = |c: char| ('\u{370}'..='\u{3ff}').contains(&c) && looks_like(c).is_some();
    has(latin) && (has(cyrillic) || has(greek))
}
