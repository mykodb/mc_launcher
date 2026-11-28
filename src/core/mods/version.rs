/// 判断 `version` 是否满足 `range`。返回 `None` 表示这个写法不认识，无法判断。
///
/// 支持 Maven 区间（`[1.20,1.21)`、`[1.12.2]`、`[1.20,)`）和比较表达式
/// （`>=1.20.1 <1.21`、`~1.20`），以及 `*` 和裸版本号。
pub fn version_satisfies(range: &str, version: &str) -> Option<bool> {
    let range = range.trim();
    if range.is_empty() || range == "*" {
        return Some(true);
    }
    if range.starts_with('[') || range.starts_with('(') {
        // Maven 的并集写法 `[46,47.1.3],[47.1.43,)`：任一段满足就算满足。
        let parts = split_union_ranges(range)?;
        let mut unknown = false;
        for part in parts {
            match maven_range(part, version) {
                Some(true) => return Some(true),
                Some(false) => {}
                None => unknown = true,
            }
        }
        return if unknown { None } else { Some(false) };
    }
    if range
        .chars()
        .any(|ch| matches!(ch, '>' | '<' | '=' | '~' | '^'))
    {
        return comparator_range(range, version);
    }
    // 裸版本号：`1.12.2` 当精确，`1.12` 当前缀。带别的字符就当不认识。
    let wanted = normalize_version(range);
    if !wanted
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_' | '+'))
    {
        return None;
    }
    let actual = normalize_version(version);
    if actual == wanted {
        return Some(true);
    }
    Some(actual.starts_with(&(wanted.clone() + ".")))
}

fn maven_range(range: &str, version: &str) -> Option<bool> {
    let lower_inclusive = range.starts_with('[');
    let upper_inclusive = range.ends_with(']');
    let inner = range
        .trim_start_matches(['[', '('])
        .trim_end_matches([']', ')']);
    let fields: Vec<&str> = inner.split(',').map(str::trim).collect();
    match fields.as_slice() {
        // `[1.12.2]` 这种单值当精确匹配（1.0 与 1.0.0 视为同一个版本）。
        [single] if !single.is_empty() => Some(
            compare_versions(&normalize_version(version), &normalize_version(single))
                == std::cmp::Ordering::Equal,
        ),
        // 正常的 `[a,b)` / `(,b]` / `[a,)`。
        [lower, upper] => {
            let actual = normalize_version(version);
            if !lower.is_empty() {
                let cmp = compare_versions(&actual, &normalize_version(lower));
                if cmp == std::cmp::Ordering::Less
                    || (cmp == std::cmp::Ordering::Equal && !lower_inclusive)
                {
                    return Some(false);
                }
            }
            if !upper.is_empty() {
                let cmp = compare_versions(&actual, &normalize_version(upper));
                if cmp == std::cmp::Ordering::Greater
                    || (cmp == std::cmp::Ordering::Equal && !upper_inclusive)
                {
                    return Some(false);
                }
            }
            Some(true)
        }
        // `[1.20,1.20.1,1.20.2]` 这种作者手写坏了的区间：判断不了，别当错误。
        _ => None,
    }
}

/// 把 Maven 的并集写法按顶层逗号拆成若干段。
fn split_union_ranges(range: &str) -> Option<Vec<&str>> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (index, ch) in range.char_indices() {
        match ch {
            '[' | '(' => depth += 1,
            ']' | ')' => depth = depth.checked_sub(1)?,
            ',' if depth == 0 => {
                if index == start {
                    return None;
                }
                parts.push(range[start..index].trim());
                start = index + 1;
            }
            _ => {}
        }
    }
    if depth != 0 {
        return None;
    }
    let last = range[start..].trim();
    if last.is_empty() {
        return None;
    }
    parts.push(last);
    Some(parts)
}

fn comparator_range(range: &str, version: &str) -> Option<bool> {
    let actual = normalize_version(version);
    let mut matched_any = false;
    for token in range.split_whitespace() {
        let (operator, value) = split_operator(token)?;
        let wanted = normalize_version(value);
        let ordering = compare_versions(&actual, &wanted);
        let ok = match operator {
            ">=" => ordering != std::cmp::Ordering::Less,
            ">" => ordering == std::cmp::Ordering::Greater,
            "<=" => ordering != std::cmp::Ordering::Greater,
            "<" => ordering == std::cmp::Ordering::Less,
            "=" | "" => ordering == std::cmp::Ordering::Equal,
            "~" => ordering != std::cmp::Ordering::Less && actual.starts_with(&wanted),
            _ => return None,
        };
        matched_any = true;
        if !ok {
            return Some(false);
        }
    }
    if matched_any { Some(true) } else { None }
}

fn split_operator(token: &str) -> Option<(&str, &str)> {
    for operator in [">=", "<=", "~", "^", ">", "<", "="] {
        if let Some(rest) = token.strip_prefix(operator) {
            return Some((operator, rest.trim()));
        }
    }
    if token.chars().next().is_some_and(|ch| ch.is_ascii_digit()) {
        return Some(("=", token));
    }
    None
}

fn normalize_version(version: &str) -> String {
    let version = version.trim();
    let version = version.strip_prefix('v').unwrap_or(version);
    version.to_ascii_lowercase()
}

/// 比较两个版本号，按 Maven 的顺序：数字段按数值比，数字大于任何限定词，
/// 限定词按 alpha < beta < milestone < rc < snapshot < release < sp 排。
fn compare_versions(left: &str, right: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let lhs = version_segments(left);
    let rhs = version_segments(right);
    let len = lhs.len().max(rhs.len());
    for index in 0..len {
        let ordering = match (lhs.get(index), rhs.get(index)) {
            (None, None) => Ordering::Equal,
            (Some(a), Some(b)) => compare_segments(a, b),
            // 一方先结束：剩下的段按「相对 release」比较，1.0 == 1.0.0，1.0-beta < 1.0。
            (Some(a), None) => compare_rest(a),
            (None, Some(b)) => compare_rest(b).reverse(),
        };
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    Ordering::Equal
}

fn compare_segments(left: &str, right: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (left.parse::<u64>(), right.parse::<u64>()) {
        (Ok(a), Ok(b)) => a.cmp(&b),
        // 数字段比限定词段新：26.1.2 > 26.1-alpha。
        (Ok(_), Err(_)) => Ordering::Greater,
        (Err(_), Ok(_)) => Ordering::Less,
        (Err(_), Err(_)) => qualifier_rank(left)
            .cmp(&qualifier_rank(right))
            .then_with(|| left.cmp(right)),
    }
}

fn compare_rest(segment: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match segment.parse::<u64>() {
        Ok(0) => Ordering::Equal,
        Ok(_) => Ordering::Greater,
        Err(_) => {
            if qualifier_rank(segment) < 6 {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        }
    }
}

fn qualifier_rank(qualifier: &str) -> u8 {
    match qualifier {
        "alpha" | "a" => 1,
        "beta" | "b" => 2,
        "milestone" | "m" => 3,
        "rc" | "cr" => 4,
        "snapshot" => 5,
        "ga" | "final" | "release" => 6,
        "sp" => 7,
        // 未知限定词排在 snapshot 和 release 之间。
        _ => 5,
    }
}

fn version_segments(version: &str) -> Vec<String> {
    version
        .split(['.', '-', '+', '_'])
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_ranges_are_parsed() {
        assert_eq!(version_satisfies("[1.20,1.21)", "1.20.1"), Some(true));
        assert_eq!(version_satisfies("[1.20,1.21)", "26.3"), Some(false));
        assert_eq!(version_satisfies("[1.12.2]", "1.12.2"), Some(true));
        assert_eq!(version_satisfies("[1.12.2]", "1.12.2-forge"), Some(false));
        assert_eq!(version_satisfies(">=1.20.1", "26.3"), Some(true));
        assert_eq!(version_satisfies(">=1.20.1 <1.21", "1.20.4"), Some(true));
        assert_eq!(version_satisfies(">=1.20.1 <1.21", "26.3"), Some(false));
        assert_eq!(version_satisfies("*", "26.3"), Some(true));
        assert_eq!(version_satisfies("[1.20,)", "1.20.1"), Some(true));
        assert_eq!(version_satisfies("~1.20", "1.20.4"), Some(true));
        assert_eq!(version_satisfies("???", "1.0"), None);
        // 并集：任一段满足即可。
        assert_eq!(
            version_satisfies("[46,47.1.3],[47.1.43,)", "47.4.0"),
            Some(true)
        );
        assert_eq!(
            version_satisfies("[46,47.1.3],[47.1.43,)", "46.5"),
            Some(true)
        );
        assert_eq!(
            version_satisfies("[46,47.1.3],[47.1.43,)", "47.1.20"),
            Some(false)
        );
        // 作者写坏的多元素区间：判断不了，返回 None（记提示，不报错）。
        assert_eq!(version_satisfies("[1.20,1.20.1,1.20.2]", "1.20.1"), None);
    }

    #[test]
    fn prerelease_qualifiers_sort_before_release() {
        // 数字段比限定词新
        assert_eq!(version_satisfies("[26.1-alpha,)", "26.1.2.125"), Some(true));
        assert_eq!(version_satisfies("[26.1-alpha,26.2)", "26.1.2"), Some(true));
        assert_eq!(version_satisfies("[26.1-beta,)", "26.1.2"), Some(true));
        // release 比预发布新
        assert_eq!(version_satisfies("[1.0-alpha,)", "1.0"), Some(true));
        assert_eq!(version_satisfies("[1.0,)", "1.0-beta"), Some(false));
        // 补零段等价
        assert_eq!(version_satisfies("[1.0]", "1.0.0"), Some(true));
        assert_eq!(version_satisfies("[1.0.6]", "1.0.6.1"), Some(false));
        assert_eq!(version_satisfies("[1.0.5,)", "1.0.6.1"), Some(true));
    }
}
