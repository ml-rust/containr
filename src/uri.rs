//! RFC 3986 URI resolution shared by the playlist and manifest parsers.

/// Resolves a relative URI against a base URI according to RFC 3986 §5.2.
///
/// Performs pure string resolution with dot-segment removal and zero network
/// dependencies.
pub fn resolve_uri(base: &str, relative: &str) -> String {
    if has_scheme(relative) {
        return relative.to_string();
    }

    let (b_scheme, b_authority, b_path, b_query) = split_uri(base);
    let (r_path, r_query, r_frag) = split_relative(relative);

    let (scheme, authority, path, query) = if let Some(rest) = relative.strip_prefix("//") {
        let (auth, path_qf) = split_authority(rest);
        let (p, q, f) = split_relative(path_qf);
        let mut out = String::new();
        if let Some(s) = b_scheme {
            out.push_str(s);
            out.push(':');
        }
        out.push_str("//");
        out.push_str(auth);
        out.push_str(&remove_dot_segments(p));
        if let Some(qv) = q {
            out.push('?');
            out.push_str(qv);
        }
        if let Some(fv) = f {
            out.push('#');
            out.push_str(fv);
        }
        return out;
    } else if r_path.is_empty() {
        (
            b_scheme,
            b_authority,
            b_path.to_string(),
            r_query.or(b_query),
        )
    } else if r_path.starts_with('/') {
        (b_scheme, b_authority, remove_dot_segments(r_path), r_query)
    } else {
        let merged = merge_paths(b_authority.is_some(), b_path, r_path);
        (b_scheme, b_authority, remove_dot_segments(&merged), r_query)
    };

    let mut out = String::new();
    if let Some(s) = scheme {
        out.push_str(s);
        out.push(':');
    }
    if let Some(a) = authority {
        out.push_str("//");
        out.push_str(a);
    }
    out.push_str(&path);
    if let Some(q) = query {
        out.push('?');
        out.push_str(q);
    }
    if let Some(f) = r_frag {
        out.push('#');
        out.push_str(f);
    }
    out
}

pub(crate) fn has_scheme(uri: &str) -> bool {
    let bytes = uri.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_alphabetic() {
        return false;
    }
    for &b in &bytes[1..] {
        if b == b':' {
            return true;
        }
        if !(b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || b == b'.') {
            return false;
        }
    }
    false
}

fn split_uri(uri: &str) -> (Option<&str>, Option<&str>, &str, Option<&str>) {
    let without_frag = uri.split('#').next().unwrap_or(uri);
    let (before_query, query) = match without_frag.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (without_frag, None),
    };
    let (scheme, after_scheme) = if has_scheme(before_query) {
        match before_query.split_once(':') {
            Some((s, rest)) => (Some(s), rest),
            None => (None, before_query),
        }
    } else {
        (None, before_query)
    };
    let (authority, path) = if let Some(rest) = after_scheme.strip_prefix("//") {
        let (auth, p) = split_authority(rest);
        (Some(auth), p)
    } else {
        (None, after_scheme)
    };
    (scheme, authority, path, query)
}

fn split_authority(rest: &str) -> (&str, &str) {
    match rest.find(['/', '?', '#']) {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    }
}

fn split_relative(uri: &str) -> (&str, Option<&str>, Option<&str>) {
    let (before_frag, frag) = match uri.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (uri, None),
    };
    let (path, query) = match before_frag.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (before_frag, None),
    };
    (path, query, frag)
}

fn merge_paths(has_authority: bool, base_path: &str, rel_path: &str) -> String {
    if has_authority && base_path.is_empty() {
        let mut out = String::with_capacity(rel_path.len() + 1);
        out.push('/');
        out.push_str(rel_path);
        out
    } else if let Some(pos) = base_path.rfind('/') {
        let mut out = String::with_capacity(pos + 1 + rel_path.len());
        out.push_str(&base_path[..=pos]);
        out.push_str(rel_path);
        out
    } else {
        rel_path.to_string()
    }
}

fn remove_dot_segments(input: &str) -> String {
    let mut inp = input;
    let mut out = String::with_capacity(input.len());

    while !inp.is_empty() {
        if let Some(rest) = inp.strip_prefix("../") {
            inp = rest;
        } else if let Some(rest) = inp.strip_prefix("./") {
            inp = rest;
        } else if let Some(rest) = inp.strip_prefix("/./") {
            inp = &inp[2..]; // keep leading '/'
            let _ = rest;
        } else if inp == "/." {
            inp = "/";
        } else if inp.starts_with("/../") {
            inp = &inp[3..]; // keep leading '/'
            pop_last_segment(&mut out);
        } else if inp == "/.." {
            inp = "/";
            pop_last_segment(&mut out);
        } else if inp == "." || inp == ".." {
            inp = "";
        } else {
            let start = usize::from(inp.starts_with('/'));
            let end = inp[start..].find('/').map_or(inp.len(), |idx| start + idx);
            out.push_str(&inp[..end]);
            inp = &inp[end..];
        }
    }

    out
}

fn pop_last_segment(out: &mut String) {
    match out.rfind('/') {
        Some(idx) => out.truncate(idx),
        None => out.clear(),
    }
}
