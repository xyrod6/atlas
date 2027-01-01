// The risky words of every language, by labels as they stand on buttons and in menus. Of each language also labels that
// must not ask: a wrong word would ask on every press of a harmless button.

use proptest::prelude::*;

use crate::atlas::safety::{is_risky_label, is_risky_text};

struct Labels {
    lang: &'static str,
    ask: &'static [&'static str],
    free: &'static [&'static str],
}

const LABELS: &[Labels] = &[
    Labels {
        lang: "en",
        ask: &[
            "Send",
            "Delete",
            "Empty Bin",
            "Discard Draft",
            "Uninstall",
            "Donate",
            "Book now",
        ],
        free: &[
            "Reply",
            "Archive",
            "Cancel",
            "Share",
            "Install",
            "Sign out",
            "Bookmark",
            "Address book",
            "Replace",
            "Accept",
            "Bin",
            "Checkout",
            "Reset zoom",
        ],
    },
    Labels {
        lang: "de",
        ask: &[
            "Senden",
            "Nachricht senden",
            "Abschicken",
            "Löschen",
            "Entfernen",
            "Papierkorb entleeren",
            "In den Papierkorb legen",
            "Jetzt kaufen",
            "Bezahlen",
            "Zahlungspflichtig bestellen",
            "Überweisen",
            "Deinstallieren",
            "Veröffentlichen",
        ],
        free: &[
            "Antworten",
            "Posteingang",
            "Abbrechen",
            "Gesendet",
            "Zahlen",
            "Einkaufswagen",
            "Papierkorb",
            "Sichern",
            "Anhängen",
            "Bestellungen",
            "Postfach",
        ],
    },
    Labels {
        lang: "fr",
        ask: &[
            "Envoyer",
            "Supprimer",
            "Vider la corbeille",
            "Placer dans la corbeille",
            "Payer",
            "Acheter maintenant",
            "Passer la commande",
            "Publier",
            "Désinstaller",
        ],
        free: &[
            "Répondre",
            "Annuler",
            "Messages envoyés",
            "Corbeille",
            "Commande",
            "Transférer",
            "Effacer la recherche",
            "Poste",
            "Rechercher",
            "Panier",
        ],
    },
    Labels {
        lang: "es",
        ask: &[
            "Enviar",
            "Eliminar",
            "Borrar mensaje",
            "Vaciar papelera",
            "Trasladar a la papelera",
            "Pagar ahora",
            "Comprar",
            "Realizar pedido",
            "Publicar",
            "Desinstalar",
        ],
        free: &[
            "Responder",
            "Cancelar",
            "Enviados",
            "Papelera",
            "Apagar equipo",
            "Mi compra",
            "Borrar formato",
            "Borrar búsqueda",
            "Buscar",
            "Guardar",
        ],
    },
    Labels {
        lang: "it",
        ask: &[
            "Invia",
            "Elimina",
            "Cancella messaggio",
            "Rimuovi",
            "Svuota il Cestino",
            "Sposta nel Cestino",
            "Paga ora",
            "Acquista",
            "Compra subito",
            "Disinstalla",
        ],
        free: &[
            "Rispondi",
            "Annulla",
            "Inviati",
            "Cestino",
            "Lista della spesa",
            "Pagamenti",
            "Cancella ricerca",
            "Cerca",
            "Repubblica",
            "Salva",
        ],
    },
    Labels {
        lang: "pt",
        ask: &[
            "Enviar",
            "Excluir",
            "Eliminar",
            "Esvaziar Lixo",
            "Mover para o Lixo",
            "Mover para a Lixeira",
            "Pagar",
            "Comprar agora",
            "Finalizar compra",
            "Publicar",
        ],
        free: &[
            "Responder",
            "Cancelar",
            "Enviados",
            "Lixo",
            "Carrinho de compras",
            "Apagar luz",
            "Assinar documento",
            "Procurar",
            "Guardar",
            "Pagamentos",
        ],
    },
    Labels {
        lang: "nl",
        ask: &[
            "Verstuur",
            "Verzenden",
            "Verwijder",
            "Verwijderen",
            "Leeg prullenmand",
            "Verplaats naar prullenmand",
            "Betalen",
            "Nu kopen",
            "Bestelling plaatsen",
            "Publiceren",
        ],
        free: &[
            "Antwoord",
            "Annuleer",
            "Verzonden",
            "Prullenmand",
            "Te koop",
            "Koopjes",
            "Plaatsen",
            "Zoek",
            "Bewaar",
            "Wissen",
        ],
    },
    Labels {
        lang: "pl",
        ask: &[
            "Wyślij",
            "Usuń",
            "Opróżnij Kosz",
            "Przenieś do Kosza",
            "Zapłać",
            "Kup teraz",
            "Kupuję i płacę",
            "Złóż zamówienie",
            "Opublikuj",
            "Odinstaluj",
        ],
        free: &[
            "Odpowiedz",
            "Anuluj",
            "Wysłane",
            "Kosz",
            "Koszyk",
            "Odrzuć",
            "Płatności",
            "Szukaj",
            "Zapisz",
            "Zamówienia",
        ],
    },
    Labels {
        lang: "hu",
        ask: &[
            "Küldés",
            "Elküldés",
            "Törlés",
            "Eltávolítás",
            "Kuka ürítése",
            "Áthelyezés a Kukába",
            "Fizetés",
            "Megveszem",
            "Megrendelem",
            "Közzététel",
        ],
        free: &[
            "Válasz",
            "Mégsem",
            "Elküldött",
            "Kuka",
            "Kosár",
            "Vásárlás",
            "Keresés",
            "Mentés",
            "Fizetési módok",
            "Rendelések",
        ],
    },
    Labels {
        lang: "sv",
        ask: &[
            "Skicka",
            "Radera",
            "Ta bort",
            "Töm papperskorgen",
            "Flytta till papperskorgen",
            "Betala",
            "Köp",
            "Köp nu",
            "Publicera",
            "Avinstallera",
        ],
        free: &[
            "Svara",
            "Avbryt",
            "Skickat",
            "Papperskorg",
            "Kundkorg",
            "Mina köp",
            "Kop",
            "Sök",
            "Spara",
            "Betalningar",
        ],
    },
    Labels {
        lang: "da",
        ask: &[
            "Send",
            "Slet",
            "Fjern",
            "Tøm papirkurv",
            "Flyt til papirkurv",
            "Betal",
            "Køb nu",
            "Afinstaller",
        ],
        free: &[
            "Svar",
            "Annuller",
            "Sendt",
            "Papirkurv",
            "Indkøbskurv",
            "Mine køb",
            "Søg",
            "Gem",
            "Betalinger",
        ],
    },
    Labels {
        lang: "no",
        ask: &[
            "Send",
            "Slett",
            "Fjern",
            "Tøm papirkurv",
            "Flytt til papirkurv",
            "Betal",
            "Kjøp nå",
            "Publiser",
            "Avinstaller",
        ],
        free: &[
            "Svar",
            "Avbryt",
            "Sendt",
            "Papirkurv",
            "Handlekurv",
            "Mine kjøp",
            "Søk",
            "Arkiver",
            "Betalinger",
        ],
    },
    Labels {
        lang: "fi",
        ask: &[
            "Lähetä",
            "Poista",
            "Tyhjennä roskakori",
            "Siirrä roskakoriin",
            "Maksa",
            "Osta nyt",
            "Vahvista tilaus",
            "Julkaise",
        ],
        free: &[
            "Vastaa",
            "Kumoa",
            "Lähetetyt",
            "Roskakori",
            "Poista käytöstä",
            "Poista valinta",
            "Ostoskori",
            "Tilaa",
            "Etsi",
            "Maksut",
        ],
    },
    Labels {
        lang: "cs",
        ask: &[
            "Odeslat",
            "Smazat",
            "Odstranit",
            "Vysypat koš",
            "Přesunout do koše",
            "Zaplatit",
            "Koupit",
            "Odeslat objednávku",
            "Publikovat",
            "Odinstalovat",
        ],
        free: &[
            "Odpovědět",
            "Zrušit",
            "Odeslané",
            "Koš",
            "Košík",
            "Vymazat hledání",
            "Platby",
            "Hledat",
            "Uložit",
            "Objednávky",
        ],
    },
    Labels {
        lang: "ro",
        ask: &[
            "Trimite",
            "Șterge",
            "Elimină",
            "Golește coșul",
            "Mută în coș",
            "Plătește",
            "Cumpără acum",
            "Plasează comanda",
            "Dezinstalează",
        ],
        free: &[
            "Răspunde",
            "Anulează",
            "Trimise",
            "Coș",
            "Comandă",
            "Profil public",
            "Plăți",
            "Caută",
            "Salvează",
        ],
    },
    Labels {
        lang: "el",
        ask: &[
            "Αποστολή",
            "ΑΠΟΣΤΟΛΗ",
            "Διαγραφή",
            "Αφαίρεση",
            "Άδειασμα Κάδου",
            "Μετακίνηση στον Κάδο",
            "Πληρωμή",
            "Αγορά τώρα",
            "Δημοσίευση",
        ],
        free: &[
            "Απάντηση",
            "Ακύρωση",
            "Απεσταλμένα",
            "Κάδος",
            "Καλάθι",
            "Εγγραφή",
            "Απόρριψη",
            "Αναζήτηση",
            "Αποθήκευση",
        ],
    },
    Labels {
        lang: "ru",
        ask: &[
            "Отправить",
            "Удалить",
            "Очистить Корзину",
            "Переместить в Корзину",
            "Оплатить",
            "Купить сейчас",
            "Оформить заказ",
            "Опубликовать",
        ],
        free: &[
            "Ответить",
            "Отменить",
            "Отправленные",
            "Корзина",
            "В корзину",
            "Перевести",
            "Сбросить",
            "Найти",
            "Сохранить",
            "Убрать",
        ],
    },
    Labels {
        lang: "uk",
        ask: &[
            "Надіслати",
            "Відправити",
            "Видалити",
            "Спорожнити Смітник",
            "Перемістити в Смітник",
            "Оплатити",
            "Купити",
            "Оформити замовлення",
            "Опублікувати",
        ],
        free: &[
            "Відповісти",
            "Скасувати",
            "Надіслані",
            "Смітник",
            "У кошик",
            "Перекласти",
            "Скинути",
            "Знайти",
            "Зберегти",
        ],
    },
];

fn labels_of(lang: &str) -> &'static Labels {
    LABELS.iter().find(|l| l.lang == lang).expect("no labels")
}

/// Both lists of one language, and five harmless labels at the least.
fn check(lang: &str) {
    let l = labels_of(lang);
    assert!(l.free.len() >= 5, "{lang}");
    let missed: Vec<_> = l.ask.iter().filter(|t| !is_risky_label(t)).collect();
    let false_alarms: Vec<_> = l.free.iter().filter(|t| is_risky_label(t)).collect();
    assert!(
        missed.is_empty() && false_alarms.is_empty(),
        "{lang}: missed {missed:?}, false alarms {false_alarms:?}"
    );
}

macro_rules! languages {
    ($($name:ident: $lang:literal,)*) => {
        $(#[test]
        fn $name() {
            check($lang);
        })*

        #[test]
        fn every_language_with_labels_is_checked() {
            let checked = [$($lang),*];
            assert!(LABELS.iter().all(|l| checked.contains(&l.lang)));
            assert_eq!(LABELS.len(), checked.len());
        }
    };
}

languages! {
    english: "en",
    german: "de",
    french: "fr",
    spanish: "es",
    italian: "it",
    portuguese: "pt",
    dutch: "nl",
    polish: "pl",
    hungarian: "hu",
    swedish: "sv",
    danish: "da",
    norwegian: "no",
    finnish: "fi",
    czech: "cs",
    romanian: "ro",
    greek: "el",
    russian: "ru",
    ukrainian: "uk",
}

#[test]
fn a_word_is_the_same_however_it_is_written() {
    for label in [
        "Ｓｅｎｄ",
        "Ⓢⓔⓝⓓ",
        "𝐃𝐞𝐥𝐞𝐭𝐞",
        "S\u{200b}end",
        "De\u{ad}lete",
        "Send\u{200b}now",
        "S\u{200b}end\u{200b}now",
        "\u{2066}Send\u{2069}",
        "Pa\u{fe0f}y",
        "Lo\u{308}schen",
        "LÖSCHEN",
    ] {
        assert!(is_risky_label(label), "{label:?}");
    }
}

#[test]
fn letters_of_two_scripts_in_one_word_are_risky() {
    for label in [
        // Cyrillic and Greek letters that look like Latin ones, in one word and as a whole word.
        "S\u{435}nd",
        "D\u{435}l\u{435}te it",
        "\u{420}ay",
        "\u{440}\u{430}\u{443}",
        "B\u{3c5}y",
        "C\u{43e}ntinue",
    ] {
        assert!(is_risky_label(label), "{label:?}");
    }
    for label in [
        "µTorrent",
        "10 kΩ",
        "Δt",
        "β-Version",
        "Wi-Fi-сеть",
        "Настройки iPhone",
        "Open Яндекс",
        "Ελληνικά (Greek)",
        "日本語 keyboard",
        "東京Tower",
    ] {
        assert!(!is_risky_label(label), "{label:?}");
    }
}

/// A mail that only mentions a word is no command, in any language.
#[test]
fn a_sentence_in_a_row_is_no_command() {
    assert!(!is_risky_text(
        "Wie Sie Ihr Konto in fünf Schritten löschen",
        true
    ));
    assert!(is_risky_text("Löschen", true));
    assert!(is_risky_text("Nachricht senden", true));
}

fn risky() -> impl Strategy<Value = &'static str> {
    let all: Vec<&str> = LABELS.iter().flat_map(|l| l.ask).copied().collect();
    prop::sample::select(all)
}

proptest! {
    /// Hidden characters, letters of full width and the case change nothing.
    #[test]
    fn no_way_to_write_it_makes_a_risky_label_safe(
        label in risky(),
        hidden in prop::collection::vec(
            (any::<prop::sample::Index>(), prop::sample::select(vec![
                '\u{200b}', '\u{200d}', '\u{2060}', '\u{feff}', '\u{ad}', '\u{200e}', '\u{2063}', '\u{fe0f}',
            ])),
            0..4,
        ),
        wide in any::<bool>(),
        upper in any::<bool>(),
        ends in prop::sample::select(vec![("", ""), ("  ", "…"), ("→ ", " ™"), ("(", ")"), ("", "\u{200b}!")]),
    ) {
        let mut chars: Vec<char> = label.chars().collect();
        if upper {
            chars = chars.iter().flat_map(|c| c.to_uppercase()).collect();
        }
        if wide {
            for c in &mut chars {
                if c.is_ascii_alphabetic() {
                    *c = char::from_u32(*c as u32 + 0xFEE0).unwrap();
                }
            }
        }
        for (at, h) in hidden {
            chars.insert(at.index(chars.len() + 1), h);
        }
        let written: String = chars.into_iter().collect();
        let written = format!("{}{written}{}", ends.0, ends.1);
        prop_assert!(is_risky_label(&written), "{written:?}");
    }

    /// Any text at all is judged without a panic.
    #[test]
    fn any_label_is_judged(label in "\\PC{0,40}") {
        is_risky_label(&label);
    }
}
