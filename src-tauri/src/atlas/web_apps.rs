//! Apps that run in the browser, by the names people say. "Open sheets" opens the address of its line, unless an app of
//! that name is installed, and the gate does not ask about these addresses (`said::carries_data`): each is fixed, so it
//! can tell its site nothing. Another app is one more line.

use url::Url;

use super::risky_words::tokens;

struct WebApp {
    /// In small letters, without accents and signs.
    names: &'static [&'static str],
    /// The front page. https, no search part, no fragment.
    address: &'static str,
    /// Other addresses of a page with nothing of the person's in it, as links and models write them.
    also: &'static [&'static str],
}

const fn app(
    names: &'static [&'static str],
    address: &'static str,
    also: &'static [&'static str],
) -> WebApp {
    WebApp {
        names,
        address,
        also,
    }
}

#[rustfmt::skip]
const APPS: &[WebApp] = &[
    app(&["sheets", "google sheets", "google sheet", "google spreadsheets"], "https://docs.google.com/spreadsheets/",
        &["https://docs.google.com/spreadsheets/create", "https://sheets.google.com/"]),
    app(&["docs", "google docs", "google doc"], "https://docs.google.com/document/",
        &["https://docs.google.com/document/create", "https://docs.google.com/"]),
    app(&["slides", "google slides"], "https://docs.google.com/presentation/",
        &["https://docs.google.com/presentation/create", "https://slides.google.com/"]),
    app(&["google forms"], "https://docs.google.com/forms/", &["https://docs.google.com/forms/create"]),
    app(&["drive", "google drive"], "https://drive.google.com/", &["https://drive.google.com/drive/my-drive",
        "https://drive.google.com/drive/home", "https://drive.google.com/drive/"]),
    app(&["gmail", "google mail"], "https://mail.google.com/",
        &["https://mail.google.com/mail/", "https://mail.google.com/mail/#inbox", "https://gmail.com/"]),
    app(&["google calendar"], "https://calendar.google.com/",
        &["https://calendar.google.com/calendar/", "https://calendar.google.com/calendar/r"]),
    app(&["google maps"], "https://www.google.com/maps/", &["https://maps.google.com/"]),
    app(&["google photos"], "https://photos.google.com/", &[]),
    app(&["google meet"], "https://meet.google.com/", &["https://meet.google.com/landing"]),
    app(&["google keep"], "https://keep.google.com/", &["https://keep.google.com/#home"]),
    app(&["google translate"], "https://translate.google.com/", &[]),
    app(&["gemini", "google gemini"], "https://gemini.google.com/", &["https://gemini.google.com/app"]),
    app(&["youtube"], "https://www.youtube.com/", &[]),
    app(&["youtube music"], "https://music.youtube.com/", &[]),
    app(&["github"], "https://github.com/", &[]),
    app(&["gitlab"], "https://gitlab.com/", &[]),
    app(&["chatgpt", "chat gpt"], "https://chatgpt.com/", &["https://chat.openai.com/"]),
    app(&["claude"], "https://claude.ai/", &["https://claude.ai/new"]),
    app(&["notion"], "https://www.notion.so/", &[]),
    app(&["figma"], "https://www.figma.com/", &["https://www.figma.com/files/"]),
    app(&["canva"], "https://www.canva.com/", &[]),
    app(&["trello"], "https://trello.com/", &[]),
    app(&["whatsapp", "whatsapp web"], "https://web.whatsapp.com/", &[]),
    app(&["telegram", "telegram web"], "https://web.telegram.org/", &["https://web.telegram.org/k/"]),
    app(&["messenger"], "https://www.messenger.com/", &[]),
    app(&["discord"], "https://discord.com/app", &["https://discord.com/channels/@me"]),
    app(&["spotify"], "https://open.spotify.com/", &[]),
    app(&["soundcloud"], "https://soundcloud.com/", &[]),
    app(&["netflix"], "https://www.netflix.com/", &["https://www.netflix.com/browse"]),
    app(&["twitch"], "https://www.twitch.tv/", &[]),
    app(&["x", "twitter"], "https://x.com/", &["https://x.com/home", "https://twitter.com/"]),
    app(&["linkedin"], "https://www.linkedin.com/", &["https://www.linkedin.com/feed/"]),
    app(&["reddit"], "https://www.reddit.com/", &[]),
    app(&["facebook"], "https://www.facebook.com/", &[]),
    app(&["instagram"], "https://www.instagram.com/", &[]),
    app(&["pinterest"], "https://www.pinterest.com/", &[]),
    app(&["bluesky"], "https://bsky.app/", &[]),
    app(&["hacker news"], "https://news.ycombinator.com/", &[]),
    app(&["wikipedia"], "https://www.wikipedia.org/", &[]),
    app(&["amazon"], "https://www.amazon.com/", &[]),
    app(&["ebay"], "https://www.ebay.com/", &[]),
    app(&["outlook on the web", "outlook web"], "https://outlook.office.com/mail/",
        &["https://outlook.office.com/", "https://outlook.live.com/mail/0/", "https://outlook.live.com/"]),
    app(&["microsoft teams web", "teams web"], "https://teams.microsoft.com/", &["https://teams.microsoft.com/v2/"]),
    app(&["icloud"], "https://www.icloud.com/", &[]),
    app(&["dropbox"], "https://www.dropbox.com/", &["https://www.dropbox.com/home"]),
];

/// The front page of the app that is called `name`.
pub(super) fn address_of(name: &str) -> Option<&'static str> {
    let words: Vec<String> = tokens(name).into_iter().map(|t| t.plain).collect();
    let name = words.join(" ");
    let called = APPS.iter().find(|a| a.names.contains(&name.as_str()));
    called.map(|a| a.address)
}

/// `address` as the list has it: without a slash at the end of its path, and at Google without the number of the account
/// ("/u/0").
fn plain(address: &Url) -> Url {
    let mut path = address.path().trim_end_matches('/');
    if address.domain().is_some_and(|d| d.ends_with(".google.com")) {
        let digit = |c: char| c.is_ascii_digit();
        let account = path.strip_suffix(digit).and_then(|p| p.strip_suffix("/u/"));
        path = account.unwrap_or(path);
    }
    let mut plain = address.clone();
    plain.set_path(&format!("{path}/"));
    plain
}

/// Whether `address` is one of the list, sign by sign.
pub(super) fn is_front_page(address: &Url) -> bool {
    let here = plain(address);
    let listed = |a: &str| Url::parse(a).is_ok_and(|a| plain(&a) == here);
    APPS.iter()
        .any(|a| listed(a.address) || a.also.iter().any(|a| listed(a)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_address_is_a_plain_one_and_every_name_has_one_line() {
        let mut names: Vec<&str> = Vec::new();
        for a in APPS {
            let url = Url::parse(a.address).unwrap();
            assert_eq!(url.as_str(), a.address, "as a browser writes it");
            assert!(
                url.query().is_none() && url.fragment().is_none(),
                "{}",
                a.address
            );
            for address in a.also.iter().chain([&a.address]) {
                let url = Url::parse(address).unwrap();
                assert!(url.scheme() == "https" && url.query().is_none(), "{url}");
                assert!(url.port().is_none() && url.username().is_empty(), "{url}");
                assert!(is_front_page(&url), "{url}");
            }
            for name in a.names {
                assert_eq!(address_of(name), Some(a.address), "{name}");
            }
            names.extend(a.names);
        }
        let all = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), all);
    }

    #[test]
    fn a_name_is_found_however_it_is_written_and_only_whole() {
        let sheets = address_of("sheets");
        assert!(sheets.is_some());
        for name in ["Google Sheets", "google sheets.", "SHEETS"] {
            assert_eq!(address_of(name), sheets, "{name}");
        }
        for name in ["", "sheet music", "my sheets from last week", "hub"] {
            assert_eq!(address_of(name), None, "{name}");
        }
    }
}
