//! Espressioni regolari di JavaScript (motore ECMAScript `regress`, in UTF-16 senza il flag `u`
//! come `new RegExp(source, flags)`): ricerca e sostituzione nel progetto (`replace.js` e
//! `search-worker.js` della versione JavaScript), con colonne e lunghezze in unità UTF-16.
use regress::{Match, Regex};

/// q e opzioni della ricerca → (source, flags) (flags con g)
pub fn build_query(q: &str, regex: bool, match_case: bool, word: bool) -> (String, String) {
    let mut source = if regex {
        q.to_string()
    } else {
        let mut s = String::with_capacity(q.len());
        for c in q.chars() {
            if ".*+?^${}()|[]\\".contains(c) {
                s.push('\\');
            }
            s.push(c);
        }
        s
    };
    if word {
        source = format!("\\b(?:{source})\\b");
    }
    (source, format!("g{}", if match_case { "" } else { "i" }))
}

/// `new RegExp(source, flags)`; l'errore con il testo di V8 per la parte che non dipende dal motore
pub fn compile(source: &str, flags: &str) -> Result<Regex, String> {
    // g non cambia il motore (lo fa lastIndex, qui il ciclo)
    let engine: String = flags.chars().filter(|c| *c != 'g').collect();
    // senza il flag u il pattern è fatto di unità UTF-16, come il testo (un emoji: due surrogati)
    Regex::from_unicode(source.encode_utf16().map(u32::from), engine.as_str())
        .map_err(|e| format!("Invalid regular expression: /{source}/{flags}: {e}"))
}

pub fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}
pub fn text(u: &[u16]) -> String {
    String::from_utf16_lossy(u)
}

/// `re.exec(line)` a partire da `last` (lastIndex)
pub fn exec(re: &Regex, line: &[u16], last: usize) -> Option<Match> {
    if last > line.len() {
        return None;
    }
    re.find_from_ucs2(line, last).next()
}

#[cfg(test)]
/// Corrispondenze non vuote di una riga, come il ciclo con lastIndex (una vuota fa avanzare di uno)
pub fn matches(re: &Regex, line: &[u16]) -> Vec<Match> {
    let mut out = vec![];
    let mut last = 0;
    while let Some(m) = exec(re, line, last) {
        if m.range.is_empty() {
            last = m.range.end + 1;
            continue;
        }
        last = m.range.end;
        out.push(m);
    }
    out
}

/// Testo sostitutivo per una corrispondenza, con i riferimenti di String.prototype.replace
/// ($$, $&, $`, $', $<nome>, $n, $nn)
pub fn expand(template: &[u16], m: &Match, input: &[u16]) -> Vec<u16> {
    let group =
        |i: usize| -> Vec<u16> { m.group(i).map(|r| input[r].to_vec()).unwrap_or_default() };
    let groups = m.captures.len() + 1; // m.length
    let has_names = m.named_groups().next().is_some();
    let mut out = vec![];
    let mut i = 0;
    let at = |k: usize| template.get(k).copied();
    let digit = |c: Option<u16>| c.filter(|c| (b'0' as u16..=b'9' as u16).contains(c));
    while i < template.len() {
        let c = template[i];
        if c != b'$' as u16 {
            out.push(c);
            i += 1;
            continue;
        }
        let next = at(i + 1);
        match next {
            Some(n) if n == b'$' as u16 => {
                out.push(n);
                i += 2;
            }
            Some(n) if n == b'&' as u16 => {
                out.extend(group(0));
                i += 2;
            }
            Some(n) if n == b'`' as u16 => {
                out.extend_from_slice(&input[..m.range.start]);
                i += 2;
            }
            Some(n) if n == b'\'' as u16 => {
                out.extend_from_slice(&input[m.range.end..]);
                i += 2;
            }
            Some(n) if n == b'<' as u16 => {
                // $<nome>: fino al primo ">"; senza ">" resta com'è
                let close = template[i + 2..].iter().position(|c| *c == b'>' as u16);
                match close {
                    Some(len) => {
                        let all = &template[i..i + 2 + len + 1];
                        let name = text(&template[i + 2..i + 2 + len]);
                        if has_names && m.named_groups().any(|(n, _)| n == name) {
                            out.extend(
                                m.named_group(&name)
                                    .map(|r| input[r].to_vec())
                                    .unwrap_or_default(),
                            );
                        } else {
                            out.extend_from_slice(all);
                        }
                        i += all.len();
                    }
                    None => {
                        out.push(c);
                        i += 1;
                    }
                }
            }
            Some(_) if digit(next).is_some() => {
                let d1 = (next.unwrap_or(0) - b'0' as u16) as usize;
                let d2 = digit(at(i + 2)).map(|d| (d - b'0' as u16) as usize);
                // $nn se il gruppo esiste, altrimenti $n e la cifra dopo come testo
                if let Some(d2) = d2 {
                    let nn = d1 * 10 + d2;
                    if nn < groups && nn > 0 {
                        out.extend(group(nn));
                        i += 3;
                        continue;
                    }
                }
                if d1 > 0 && d1 < groups {
                    out.extend(group(d1));
                    if let Some(d2) = d2 {
                        out.push(b'0' as u16 + d2 as u16);
                        i += 3;
                    } else {
                        i += 2;
                    }
                } else {
                    let len = if d2.is_some() { 3 } else { 2 };
                    out.extend_from_slice(&template[i..i + len]);
                    i += len;
                }
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// Testo di un file con le sostituzioni, riga per riga come la ricerca; skip: "riga:colonna"
/// (da 1) da lasciare com'è. (testo, quante)
pub fn replace_text(
    text_in: &str,
    re: &Regex,
    template: &str,
    skip: &std::collections::HashSet<String>,
) -> (String, usize) {
    let template = utf16(template);
    let mut count = 0;
    let lines: Vec<String> = text_in
        .split('\n')
        .enumerate()
        .map(|(i, line)| {
            let line = utf16(line);
            let mut out: Vec<u16> = vec![];
            let mut last = 0;
            let mut from = 0;
            while let Some(m) = exec(re, &line, from) {
                if m.range.is_empty() {
                    from = m.range.end + 1;
                    continue;
                }
                from = m.range.end;
                if skip.contains(&format!("{}:{}", i + 1, m.range.start + 1)) {
                    continue;
                }
                out.extend_from_slice(&line[last..m.range.start]);
                out.extend(expand(&template, &m, &line));
                last = m.range.end;
                count += 1;
            }
            if last > 0 {
                out.extend_from_slice(&line[last..]);
                text(&out)
            } else {
                text(&line)
            }
        })
        .collect();
    (lines.join("\n"), count)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rep(text_in: &str, q: &str, regex: bool, template: &str) -> (String, usize) {
        let (s, f) = build_query(q, regex, true, false);
        replace_text(
            text_in,
            &compile(&s, &f).unwrap(),
            template,
            &Default::default(),
        )
    }

    #[test]
    fn query_e_sostituzioni_come_javascript() {
        assert_eq!(
            build_query("a.b(", false, false, true).0,
            "\\b(?:a\\.b\\()\\b"
        );
        assert_eq!(
            rep("userName", "user(Name)", true, "x$1$$$&").0,
            "xName$userName"
        );
        assert_eq!(rep("abc", "(b)", true, "[$`|$']").0, "a[a|c]c");
        assert_eq!(rep("abc", "(b)", true, "$2$10$01$<n>").0, "a$2b0b$<n>c");
        assert_eq!(rep("abc", "(?<n>b)", true, "$<n>$<m>").0, "ab$<m>c");
        assert_eq!(rep("a😀b", "b", false, "c"), ("a😀c".into(), 1));
        // corrispondenze vuote: si va avanti di uno, non contano
        assert_eq!(rep("abc", "x*", true, "-"), ("abc".into(), 0));
        let re = compile("total", "gi").unwrap();
        let line = utf16("😀 TOTAL total");
        let m: Vec<_> = matches(&re, &line).iter().map(|m| m.range.start).collect();
        assert_eq!(m, [3, 9]);
        assert_eq!(rep("a😀b😀", "😀", false, "-"), ("a-b-".into(), 2));
        assert_eq!(rep("a😀b", "😀", true, "$&$&"), ("a😀😀b".into(), 1));
        assert!(
            compile("(", "gi")
                .unwrap_err()
                .starts_with("Invalid regular expression: /(/gi: ")
        );
    }
}
