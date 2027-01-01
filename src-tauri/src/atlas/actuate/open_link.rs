//! A link opened in the browser that is in front already: no activation follows, the page in its window changes.

use super::*;

/// The longest wait for the page to change, and the longest until a changed one is at rest.
pub const LINK_SEEN_MS: u64 = 1_000;
pub const LINK_OPEN_MS: u64 = 2_000;
/// The new page is at rest when window, title and address stay the same this long: a tab is called by its address
/// first.
pub const LINK_REST_MS: u64 = 300;

/// What the browser shows: its front window (`CFHash`), that window's title and address, which follow the tab in
/// front.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrontPage {
    pub window: u64,
    pub title: String,
    /// The address of the page in front, where the browser tells it (Chrome does).
    pub address: Option<String>,
}

/// What the page in front is, compared with the one before the link was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shown {
    Old,
    Another,
    /// What a page also does by itself: another title (new messages) where there is no address to compare, or
    /// another address within the site of the link (a scrolled list) that is not the link.
    Unsure,
}

/// The host of an address, without "www.".
fn host(address: &str) -> Option<String> {
    let url = url::Url::parse(address).ok()?;
    let host = url.host_str()?;
    Some(host.strip_prefix("www.").unwrap_or(host).to_string())
}

/// Whether `address` is the link `url`, on the same host already: the same path but for a slash at its end, the same
/// query, and the same fragment when the link has one.
fn is_link(address: &str, url: &str) -> bool {
    let (Ok(now), Ok(link)) = (url::Url::parse(address), url::Url::parse(url)) else {
        return false;
    };
    now.path().trim_end_matches('/') == link.path().trim_end_matches('/')
        && now.query() == link.query()
        && (link.fragment().is_none() || now.fragment() == link.fragment())
}

impl FrontPage {
    /// `url` is the link. A page that goes on within its own site is the old one when the link leads to another
    /// site, and when it leads to the same one only the link itself is surely another page, if the old one was not
    /// that already.
    fn against(&self, before: &FrontPage, url: &str) -> Shown {
        if self.window != before.window {
            return Shown::Another;
        }
        match (&before.address, &self.address) {
            (Some(then), Some(now)) if then == now => Shown::Old,
            (Some(then), Some(now)) => {
                let was_link = is_link(then, url);
                let (then, asked) = (host(then), host(url));
                let moved_on = then.is_some() && then == host(now);
                if !moved_on || asked.is_none() {
                    Shown::Another
                } else if asked != then {
                    Shown::Old
                } else if is_link(now, url) && !was_link {
                    Shown::Another
                } else {
                    Shown::Unsure
                }
            }
            _ if self.title == before.title => Shown::Old,
            _ => Shown::Unsure,
        }
    }
}

/// What the wait for an opened link looks at.
pub trait LinkIo {
    fn drain_events(&self) -> Vec<DeskEvent>;
    /// `None`: it cannot be read now.
    fn front_page(&self) -> Option<FrontPage>;
    fn may_continue(&self) -> bool;
    fn sleep_ms(&self, ms: u64);
    fn now_ms(&self) -> u64;
}

/// Waits until the link `url` shows in the app `browser`, which was in front with the page `before` when it was
/// sent: until another window or page is in front and stays the same for `LINK_REST_MS` (or `LINK_OPEN_MS` is
/// over). Verified only when its window or address says that it is another one (`FrontPage::against`). On
/// another site it need not be the page of the link, since a redirect ends elsewhere: an old page that leaves its
/// site by itself in that time passes for it. The other way round, a link that is sent on within the site of the old
/// page proves nothing. The browser's own events are no evidence: they carry no page, and one that plays or scrolls
/// sends them all the time. Nor is another app that comes to the front, which ends the wait: the browser takes this
/// link, so something else brought that app there.
pub fn link_opened(io: &dyn LinkIo, browser: i32, url: &str, before: &FrontPage) -> VerifyOutcome {
    let began = io.now_ms();
    let mut page: Option<(FrontPage, u64)> = None;
    loop {
        let elsewhere =
            |e: &DeskEvent| matches!(e, DeskEvent::AppActivated { .. }) && event_pid(e) != browser;
        if io.drain_events().iter().any(elsewhere) {
            return VerifyOutcome::NoEvidence;
        }
        let now = io.now_ms().saturating_sub(began);
        if let Some(p) = io.front_page() {
            page = match page {
                _ if p.against(before, url) == Shown::Old => None,
                Some((q, since)) if q == p => Some((q, since)),
                _ => Some((p, now)),
            };
        }
        let over = match &page {
            Some((p, since)) if now - since >= LINK_REST_MS || now >= LINK_OPEN_MS => {
                return match p.against(before, url) {
                    Shown::Another => {
                        crate::atlas::logfile::line(&format!(
                            "[atlas-act] pid {browser} OpenUrl verified by page"
                        ));
                        VerifyOutcome::Verified
                    }
                    Shown::Old | Shown::Unsure => VerifyOutcome::NoEvidence,
                }
            }
            Some(_) => false,
            None => now >= LINK_SEEN_MS,
        };
        if over || !io.may_continue() {
            return VerifyOutcome::NoEvidence;
        }
        io.sleep_ms(VERIFY_POLL_MS);
    }
}
