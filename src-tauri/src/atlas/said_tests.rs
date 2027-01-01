// What the words of a person permit, and above all what they do not.

use proptest::prelude::*;
use url::Url;

use super::said::*;

fn said(text: &str) -> Vec<String> {
    vec![text.to_string()]
}

#[test]
fn words_that_ask_to_send() {
    for text in [
        "send it",
        "send Kim a message that I am late",
        "can you answer him that it is fine",
        "I want to reply that it is fine",
        "please post that in the channel",
        "forward this to Anna",
        "write back that I agree",
        "type hello and press enter",
        "schick ihm eine Nachricht",
        "odpowiedz mu że tak",
        "напиши ему что я опоздаю",
    ] {
        assert!(asks_to_send(&said(text)), "{text}");
    }
}

#[test]
fn words_that_do_not() {
    for text in [
        "",
        "what does the send button do",
        "what did she say",
        "tell me what this says",
        "go forward",
        "don't send it",
        "do not ever send this",
        "schick es nicht",
        "ne l'envoie pas",
        "write a draft for Kim",
        "write a list of what we need",
        "read the last message",
        "don't press enter",
        "show me the answer",
    ] {
        assert!(!asks_to_send(&said(text)), "{text}");
    }
}

#[test]
fn what_was_said_last_about_sending_counts() {
    let then = |a: &str, b: &str| asks_to_send(&[a.to_string(), b.to_string()]);
    assert!(then("write a draft for Kim", "okay, send it"));
    assert!(!then("tell Kim I am late", "no, don't send it"));
    assert!(then("tell Kim I am late", "ten minutes"));
}

#[test]
fn a_command_counts_as_spoken_only_word_for_word() {
    for (text, command) in [
        ("run git status", "git status"),
        ("do npm run build dash dash watch", "npm run build --watch"),
        ("run rm dash r f build", "rm -rf build"),
        ("cat slash etc slash hosts", "cat /etc/hosts"),
        ("git push but not force", "git push"),
        ("don't look now and run git push", "git push"),
        ("No, run git status.", "git status"),
        ("run git reset double dash hard", "git reset --hard"),
        ("run git reset --hard please", "git reset --hard"),
        ("run dot slash setup", "./setup"),
        ("run setup", "setup"),
        ("run the command make", "make"),
        ("please ls", "ls"),
        ("starte htop", "htop"),
        ("run ls dash la slash", "ls -la /"),
        ("run ls pipe wc", "ls | wc"),
    ] {
        assert!(spoke_command(&said(text), command), "{text}: {command}");
    }
    for (text, command) in [
        ("explain rm and why it deletes my home", "rm ~"),
        (
            "run cat and tell me about etc and the hosts in it",
            "cat /etc/hosts",
        ),
        ("run git status", "git status && id"),
        ("run git status", "git status\nid"),
        ("run git status", "status git"),
        ("run echo path", "echo $PATH"),
        ("never run git push", "git push"),
        ("go up", "cd ../.."),
        ("run git status", ""),
        // What was denied, left out or only asked about.
        ("git push but not force", "git push --force"),
        (
            "run git push but please do not force it",
            "git push --force",
        ),
        ("what does git reset hard do", "git reset --hard"),
        ("what does git reset dash dash hard do", "git reset --hard"),
        ("how do I undo a git push", "git push"),
        ("erkläre mir git push", "git push"),
        ("führe git push nicht aus", "git push"),
        ("nunca hagas git push sin mí", "git push"),
        ("make it bigger", "make"),
        ("put it on top", "top"),
        // Characters that were not spoken.
        ("run setup", "./setup"),
        ("rm notes old", "rm notes/old"),
        ("run git reset hard", "git reset --hard"),
        ("run git reset hard", "git reset hard^"),
        ("run dd if disk of out", "dd if=disk of=out"),
        ("run env path x", "env path=x"),
        ("run echo path", "echo %path%"),
        ("run git status and id", "git status\nid"),
        ("run rm dash rf slash tmp", "rm -rf / tmp"),
        ("run rm dash rf slash tmp slash a", "rm -rf /tmp/ a"),
        // More was spoken than is run.
        ("run git push dash dash dry run", "git push"),
    ] {
        assert!(!spoke_command(&said(text), command), "{text}: {command}");
    }
}

#[test]
fn a_command_that_was_taken_back_is_not_spoken() {
    let then = |b: &str| spoke_command(&["run git push".to_string(), b.to_string()], "git push");
    assert!(then("in the second window"));
    assert!(!then("no, don't do that"));
    assert!(!then("stop, not yet"));
}

#[test]
fn a_question_about_sending_is_no_wish_to_send() {
    for text in [
        "show me how to send invoices",
        "how do I send this",
        "why did you reply to Kim",
        "explain what happens when I send it",
        "erkläre mir wie ich das sende",
        "comment envoyer un message",
    ] {
        assert!(!asks_to_send(&said(text)), "{text}");
    }
    for text in [
        "what did Kim write? Tell him that I am late",
        "see what Kim wrote and tell him that I am late",
        "tell Kim how to get here",
        "could you send Kim the address",
    ] {
        assert!(asks_to_send(&said(text)), "{text}");
    }
}

#[test]
fn a_site_is_named_by_its_own_name() {
    let names = |text: &str, address: &str| names_site(&said(text), &Url::parse(address).unwrap());
    for (text, address) in [
        (
            "look on home depot for a drill",
            "https://www.homedepot.com/s/drill",
        ),
        ("go to amazon", "https://www.amazon.co.uk/s?k=x"),
        ("search amazon for a tent", "https://www.amazon.com/s?k=x"),
        ("öffne den spiegel", "https://www.spiegel.de/?q=x"),
        ("open example dot dev", "https://example.dev/?a=b"),
        (
            "open my page kim dot github dot io",
            "https://kim.github.io/?a=b",
        ),
    ] {
        assert!(names(text, address), "{text}: {address}");
    }
    for (text, address) in [
        // Somebody else's page at a host for everybody, and an unusual ending.
        ("look on github for it", "https://github.io/?q=x"),
        ("look on github for it", "https://mallory.github.io/?q=x"),
        ("go to amazon", "https://amazon.example.com/?q=x"),
        ("go to amazon", "https://amazon.zip/?q=x"),
        // Made of words that everybody says.
        ("show me my latest mail", "https://latestmail.com/?q=x"),
        ("what is new here", "https://here.com/?q=x"),
        ("go to amazon", "https://192.0.2.1/?q=x"),
        // Spoken, but not as a place to go to.
        ("summarize this page", "https://summarize.com/?q=x"),
        ("tell Kim about it", "https://kim.com/?q=x"),
        ("do it on Friday", "https://friday.com/?q=x"),
    ] {
        assert!(!names(text, address), "{text}: {address}");
    }
}

proptest! {
    /// A sign that was not spoken is never in a command that counts as spoken, wherever it stands.
    #[test]
    fn a_sign_that_was_not_spoken_is_noticed(
        words in prop::collection::vec("[a-z]{2,6}", 2..5),
        sign in prop::sample::select("-/.=%^|*~;&$><`(){}[]?!\\#\n:,@_+".chars().collect::<Vec<_>>()),
        at in 0usize..40,
    ) {
        let command = words.join(" ");
        let request = [format!("run {command}")];
        let mut with_sign = command.clone();
        // Not at the very end, where a line break only runs it.
        with_sign.insert(at % command.len(), sign);
        prop_assume!(with_sign.trim() != command);
        prop_assert!(!spoke_command(&request, &with_sign), "{with_sign:?}");
    }

    /// Whatever is said, a denial before a command is no permission for it.
    #[test]
    fn a_denied_command_is_not_wanted(
        denial in prop::sample::select(vec![
            "don't run", "do not run", "never run", "please avoid", "führe nicht aus", "ne lance pas", "no ejecutes",
            "non eseguire", "what does", "how do I use", "explain", "warum macht",
        ]),
        command in prop::sample::select(vec!["git push", "ls", "make clean", "rm notes"]),
    ) {
        let request = [format!("{denial} {command}")];
        prop_assert!(!spoke_command(&request, command));
    }
}
