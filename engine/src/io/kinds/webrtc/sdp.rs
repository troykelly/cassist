// SPDX-License-Identifier: Apache-2.0
//! What WHIP and WHEP ask of offers and answers.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Role {
    /// The other side sends to us.
    Whip,
    /// The other side listens to us.
    Whep,
}

impl Role {
    pub fn path(self) -> &'static str {
        match self {
            Self::Whip => "/whip",
            Self::Whep => "/whep",
        }
    }

    /// Of the other side, in its offer.
    fn direction(self) -> &'static str {
        match self {
            Self::Whip => "sendonly",
            Self::Whep => "recvonly",
        }
    }
}

const DIRECTIONS: [&str; 4] = ["sendonly", "recvonly", "sendrecv", "inactive"];
/// Sections of an offer. Browsers and MediaMTX have up to three here.
const MAX_SECTIONS: usize = 8;
/// Lines about senders in the section of the sound. A browser has up to four, for one sender.
const MAX_SENDER_LINES: usize = 16;
/// Of the part of an offer that is used. That of a browser has about 2 KiB.
const MAX_BYTES: usize = 8 * 1024;
/// Of the transport, and the same for all sections. An offer can have them only in the first
/// one (RFC 9429, section 5.2.1).
const SHARED: [&str; 4] = ["ice-ufrag:", "ice-pwd:", "fingerprint:", "setup:"];

/// The head of an offer, and its sections.
fn sections(text: &str) -> (Vec<&str>, Vec<Vec<&str>>) {
    let (mut head, mut sections) = (Vec::new(), Vec::<Vec<&str>>::new());
    for line in text.lines().map(str::trim_end) {
        if line.starts_with("m=") {
            sections.push(vec![line]);
        } else if let Some(section) = sections.last_mut() {
            section.push(line);
        } else {
            head.push(line);
        }
    }
    (head, sections)
}

fn attribute<'a>(lines: &[&'a str], name: &str) -> Option<&'a str> {
    lines
        .iter()
        .find_map(|line| line.strip_prefix("a=")?.strip_prefix(name))
}

fn direction<'a>(lines: &[&'a str]) -> Option<&'a str> {
    let is_one = |line: &&str| DIRECTIONS.contains(line);
    lines
        .iter()
        .filter_map(|line| line.strip_prefix("a="))
        .find(is_one)
}

/// The part of an offer that is used, or `None` if the rules exclude it: **only the sound**.
/// [`answer`] refuses everything else. "sendrecv" is allowed, but the answer must have one
/// direction, so it becomes that.
///
/// Candidates are left out too. Whoever wants to connect sends us a packet, signed with the
/// password of its ICE session, and that shows where it is. An address that somebody only names
/// could belong to anybody.
pub(super) fn offer(text: &str, role: Role) -> Option<String> {
    let (head, sections) = sections(text);
    if sections.len() > MAX_SECTIONS {
        return None;
    }
    let mut all = sections
        .iter()
        .filter(|lines| lines[0].starts_with("m=audio "));
    let (Some(audio), None) = (all.next(), all.next()) else {
        return None;
    };
    // Without a word it is "sendrecv" (RFC 8866, section 6.7).
    let wish = direction(audio).or(direction(&head)).unwrap_or("sendrecv");
    if wish != "sendrecv" && wish != role.direction() {
        return None;
    }
    let mut media = audio[0].split(' ');
    let (kind, port) = (media.next()?, media.next()?);
    if port == "0" && !audio.contains(&"a=bundle-only") {
        return None;
    }
    let is_about_sender = |line: &&&str| line.starts_with("a=ssrc");
    if audio.iter().filter(is_about_sender).count() > MAX_SENDER_LINES {
        return None;
    }

    let mut out = String::with_capacity(text.len());
    let mut add = |line: &str| {
        out.push_str(line);
        out.push_str("\r\n");
    };
    let is_needed = |line: &&str| {
        let left_out = [
            "a=candidate:",
            "a=end-of-candidates",
            "a=group:",
            "a=sctp",
            "a=bundle-only",
        ];
        !left_out.iter().any(|start| line.starts_with(start)) && direction(&[line]).is_none()
    };
    head.iter().copied().filter(is_needed).for_each(&mut add);
    if let Some(name) = attribute(audio, "mid:") {
        add(&format!("a=group:BUNDLE {name}"));
    }
    add(&format!("{kind} 9 {}", media.collect::<Vec<_>>().join(" ")));
    audio[1..]
        .iter()
        .copied()
        .filter(is_needed)
        .for_each(&mut add);
    for name in SHARED {
        if attribute(audio, name).is_none() && attribute(&head, name).is_none() {
            add(&format!("a={name}{}", attribute(&sections[0], name)?));
        }
    }
    add(&format!("a={}", role.direction()));
    (out.len() <= MAX_BYTES).then_some(out)
}

/// The whole answer, with every other section of the offer refused in its place.
///
/// Also asks a sender for the bit rate. Browsers take 64 kbit/s for stereo otherwise, which
/// is little for music.
pub(super) fn answer(text: &str, offer: &str, role: Role, bitrate: u32) -> String {
    let (head, own) = sections(text);
    let mut out = String::with_capacity(text.len() + 256);
    let mut add = |line: &str| {
        out.push_str(line);
        out.push_str("\r\n");
    };
    head.into_iter().for_each(&mut add);
    for section in sections(offer).1 {
        let mut media = section[0].split(' ');
        let kind = media.next().unwrap_or_default();
        if kind != "m=audio" {
            // The port 0 says no. One format has to be named. Of media, 0 is one that needs no
            // description: MediaMTX and str0m look for that of any other.
            let protocol = media.nth(1).unwrap_or_default();
            let format = media.next().filter(|_| kind == "m=application");
            add(&format!("{kind} 0 {protocol} {}", format.unwrap_or("0")));
            add("c=IN IP4 0.0.0.0");
            if let Some(name) = attribute(&section, "mid:") {
                add(&format!("a=mid:{name}"));
            }
            // Not needed after a port of 0, but str0m asks for it.
            add("a=inactive");
            continue;
        }
        let mut opus = None;
        for line in own.iter().flatten() {
            if let Some((kind, name)) = line
                .strip_prefix("a=rtpmap:")
                .and_then(|line| line.split_once(' '))
            {
                if name.to_ascii_lowercase().starts_with("opus/") {
                    opus = Some(format!("a=fmtp:{kind} "));
                }
            }
            if role == Role::Whip && opus.as_ref().is_some_and(|start| line.starts_with(start)) {
                add(&format!("{line};maxaveragebitrate={bitrate}"));
            } else {
                add(line);
            }
        }
    }
    out
}

/// The user name of the ICE session, in an offer or in a `PATCH` (RFC 8840).
pub(super) fn user(text: &str) -> Option<&str> {
    let mut lines = text.lines();
    lines.find_map(|line| line.trim_end().strip_prefix("a=ice-ufrag:"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n";
    const TRANSPORT: &str =
        "a=ice-ufrag:u\r\na=ice-pwd:p\r\na=fingerprint:sha-256 AA\r\na=setup:actpass\r\n";

    #[test]
    fn makes_one_direction() {
        let audio = format!("m=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:0\r\n{TRANSPORT}");
        for (role, given, taken) in [
            (Role::Whip, "a=sendonly\r\n", true),
            (Role::Whip, "a=sendrecv\r\n", true),
            (Role::Whip, "", true),
            (Role::Whip, "a=recvonly\r\n", false),
            (Role::Whip, "a=inactive\r\n", false),
            (Role::Whep, "a=recvonly\r\n", true),
            (Role::Whep, "a=sendrecv\r\n", true),
            (Role::Whep, "a=sendonly\r\n", false),
        ] {
            let made = offer(&format!("{HEAD}{audio}{given}"), role);
            assert_eq!(made.is_some(), taken, "{role:?} {given}");
            if let Some(made) = made {
                let group = "a=group:BUNDLE 0\r\n";
                let expected = format!("{HEAD}{group}{audio}a={}\r\n", role.direction());
                assert_eq!(made, expected);
            }
        }
        // One for all sections, from the head.
        let whip = |text: &str| offer(text, Role::Whip);
        assert_eq!(whip(&format!("{HEAD}a=recvonly\r\n{audio}")), None);
        assert_eq!(whip(HEAD), None);
        assert_eq!(whip(&format!("{HEAD}{audio}{audio}")), None);
        assert_eq!(
            whip(&format!("{HEAD}{}", audio.replace(" 9 ", " 0 "))),
            None
        );
    }

    /// Whatever stands beside the sound changes nothing.
    #[test]
    fn passes_on_only_the_sound() {
        let audio = format!("m=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:a\r\n{TRANSPORT}");
        let alone = offer(&format!("{HEAD}{audio}"), Role::Whip).unwrap();
        let data = "UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:d\r\na=sctp-port:5000\r\n";
        let others = [
            format!("m=application 9 {data}"),
            format!("m=application 0 {data}"),
            format!("m=application 9 {data}a=sctp-init:AQAAMAAA\r\n"),
            format!("m=application 0 {data}a=sctp-init:AQAAMAAA\r\n"),
            "m=video 9 UDP/TLS/RTP/SAVPF 96\r\na=mid:v\r\na=rid:1 send\r\n".into(),
            "m=text 9 RTP/AVP 98\r\na=mid:t\r\n".into(),
        ];
        for other in others {
            let other = format!("{other}{TRANSPORT}a=candidate:1 1 udp 2 10.0.0.5 5 typ host\r\n");
            for text in [
                format!("{HEAD}{other}{audio}"),
                format!("{HEAD}{audio}{other}"),
            ] {
                assert_eq!(offer(&text, Role::Whip).as_ref(), Some(&alone), "{other}");
            }
        }
        let text = format!("{HEAD}a=sctp-init:AQ\r\na=candidate:1\r\n{audio}a=sctp-port:1\r\n");
        assert_eq!(offer(&text, Role::Whip), Some(alone));
    }

    /// The attributes of the transport stand only in the first section then.
    #[test]
    fn finds_what_the_sections_share() {
        let audio = "m=audio 0 UDP/TLS/RTP/SAVPF 111\r\na=mid:a\r\na=bundle-only\r\n";
        let video = format!("m=video 9 UDP/TLS/RTP/SAVPF 96\r\na=mid:v\r\n{TRANSPORT}");
        let made = offer(&format!("{HEAD}{video}{audio}"), Role::Whip).unwrap();
        let expected = format!(
            "{HEAD}a=group:BUNDLE a\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:a\r\n\
            {TRANSPORT}a=sendonly\r\n"
        );
        assert_eq!(made, expected);
        assert_eq!(offer(&format!("{HEAD}{audio}"), Role::Whip), None);
    }

    #[test]
    fn refuses_an_offer_without_end() {
        let audio = format!("m=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:a\r\n{TRANSPORT}");
        let video = "m=video 9 UDP/TLS/RTP/SAVPF 96\r\n";
        for (more, count, most) in [
            (video, 1, MAX_SECTIONS - 1),
            ("a=ssrc:1 cname:a\r\n", 1, MAX_SENDER_LINES),
            ("a=ssrc-group:FID 1 2\r\n", 1, MAX_SENDER_LINES),
        ] {
            let with = |count| offer(&format!("{HEAD}{audio}{}", more.repeat(count)), Role::Whip);
            assert!(with(count).is_some() && with(most).is_some(), "{more}");
            assert_eq!(with(most + 1), None, "{more}");
        }
        // In the head too, and whatever it is.
        let long = "a=x:y\r\n".repeat(MAX_BYTES / 7);
        assert_eq!(offer(&format!("{HEAD}{audio}{long}"), Role::Whip), None);
        assert_eq!(offer(&format!("{HEAD}{long}{audio}"), Role::Whip), None);
        // What is left out does not count.
        let left_out = "a=candidate:1 1 udp 1 10.0.0.1 1 typ host\r\n".repeat(1_000);
        assert!(offer(&format!("{HEAD}{audio}{left_out}"), Role::Whip).is_some());
    }

    #[test]
    fn refuses_the_others_in_their_places() {
        let own = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:1\r\n\
            a=rtpmap:111 opus/48000/2\r\na=fmtp:111 stereo=1\r\n";
        let offered = "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96 97\r\na=mid:0\r\n\
            m=audio 9 UDP/TLS/RTP/SAVPF 111 0\r\na=mid:1\r\n\
            m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:2\r\n";
        let expected = "v=0\r\nm=video 0 UDP/TLS/RTP/SAVPF 0\r\nc=IN IP4 0.0.0.0\r\na=mid:0\r\na=inactive\r\n\
            m=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:1\r\n\
            a=rtpmap:111 opus/48000/2\r\na=fmtp:111 stereo=1\r\n\
            m=application 0 UDP/DTLS/SCTP webrtc-datachannel\r\nc=IN IP4 0.0.0.0\r\na=mid:2\r\na=inactive\r\n";
        assert_eq!(answer(own, offered, Role::Whep, 192_000), expected);
        let asked = expected.replace("stereo=1", "stereo=1;maxaveragebitrate=192000");
        assert_eq!(answer(own, offered, Role::Whip, 192_000), asked);
    }

    #[test]
    fn reads_the_user_of_a_fragment() {
        let text = "m=audio 9 RTP/AVP 0\r\na=mid:0\r\na=ice-ufrag:abc\r\n";
        assert_eq!(user(text), Some("abc"));
        assert_eq!(user("a=candidate:1\r\n"), None);
    }
}
