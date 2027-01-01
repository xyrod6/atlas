//! Verifies a link opened in the browser already in front: no activation follows, its page changes.

use super::*;

/// Longest wait for the page to change, and for a changed one to come to rest.
pub const LINK_SEEN_MS: u64 = 1_000;
pub const LINK_OPEN_MS: u64 = 2_000;
/// Window, title and address unchanged this long: a tab is titled by its address first.
pub const LINK_REST_MS: u64 = 300;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrontPage {
    pub window: u64,
    pub title: String,
    /// Only where the browser tells it (Chrome does).
    pub address: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shown {
    Old,
    Another,
    /// A change a page also makes by itself: a new title with no address, or a same-site address that is not the link.
    Unsure,
}

fn host(address: &str) -> Option<String> {
    let url = url::Url::parse(address).ok()?;
    let host = url.host_str()?;
    Some(host.strip_prefix("www.").unwrap_or(host).to_string())
}

/// Assumes the same host: compares path (trailing slash aside), query, and fragment if the link has one.
fn is_link(address: &str, url: &str) -> bool {
    let (Ok(now), Ok(link)) = (url::Url::parse(address), url::Url::parse(url)) else {
        return false;
    };
    now.path().trim_end_matches('/') == link.path().trim_end_matches('/')
        && now.query() == link.query()
        && (link.fragment().is_none() || now.fragment() == link.fragment())
}

impl FrontPage {
    /// A page moving within its own site proves nothing: within the link's site only the link itself is surely new.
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

pub trait LinkIo {
    fn drain_events(&self) -> Vec<DeskEvent>;
    /// `None`: it cannot be read now.
    fn front_page(&self) -> Option<FrontPage>;
    fn may_continue(&self) -> bool;
    fn sleep_ms(&self, ms: u64);
    fn now_ms(&self) -> u64;
}

/// Waits for `url` to show in `browser`. Browser events are no evidence: a page that plays or scrolls sends them
/// all the time. Another app coming to the front ends the wait: something else brought it there.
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
