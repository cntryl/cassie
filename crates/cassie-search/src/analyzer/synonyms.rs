use std::collections::{BTreeMap, BTreeSet};

use super::{
    AnalyzerConfig, MAX_SYNONYM_GROUPS, MAX_SYNONYM_GROUP_MEMBERS, MAX_SYNONYM_MEMBER_BYTES,
    MAX_SYNONYM_OPTION_BYTES,
};

impl AnalyzerConfig {
    /// Parses symmetric groups. Existing English definitions can acquire the same
    /// stem after an upgrade, both within one group and across groups.
    pub(super) fn parse_synonyms(
        &self,
        raw: &str,
        merge_stems: bool,
    ) -> Result<BTreeMap<String, String>, String> {
        let raw = raw.trim().trim_matches('\'').trim_matches('"');
        if raw.len() > MAX_SYNONYM_OPTION_BYTES {
            return Err(format!(
                "synonyms option exceeds {MAX_SYNONYM_OPTION_BYTES} bytes"
            ));
        }
        if raw.contains("=>") {
            return Err(
                "unsupported synonym syntax '=>'; use symmetric 'a,b;c,d' groups".to_string(),
            );
        }

        let base = Self {
            synonyms: BTreeMap::new(),
            ..self.clone()
        };
        let mut map = BTreeMap::new();
        for (index, group) in raw
            .split(';')
            .filter(|group| !group.trim().is_empty())
            .enumerate()
        {
            if index >= MAX_SYNONYM_GROUPS {
                return Err(format!("synonyms exceed {MAX_SYNONYM_GROUPS} groups"));
            }
            let terms = analyze_group(&base, group, merge_stems)?;
            if merge_stems {
                merge_group(&mut map, terms);
            } else {
                insert_group(&mut map, terms)?;
            }
        }
        Ok(map)
    }
}

fn analyze_group(
    base: &AnalyzerConfig,
    group: &str,
    merge_stems: bool,
) -> Result<BTreeSet<String>, String> {
    let mut analyzed = BTreeSet::new();
    let mut member_count = 0;
    for member in group.split(',').map(str::trim) {
        member_count += 1;
        if member_count > MAX_SYNONYM_GROUP_MEMBERS {
            return Err(format!(
                "synonym group exceeds {MAX_SYNONYM_GROUP_MEMBERS} members"
            ));
        }
        if member.len() > MAX_SYNONYM_MEMBER_BYTES {
            return Err(format!(
                "synonym member exceeds {MAX_SYNONYM_MEMBER_BYTES} bytes"
            ));
        }
        let mut tokens = base.analyze(member);
        if tokens.len() != 1 {
            return Err(format!(
                "synonym member '{member}' must analyze to exactly one term"
            ));
        }
        analyzed.insert(tokens.remove(0));
    }
    if member_count < 2 || (!merge_stems && analyzed.len() < 2) {
        return Err(format!(
            "synonym group '{}' needs at least two distinct members",
            group.trim()
        ));
    }
    Ok(analyzed)
}

fn insert_group(map: &mut BTreeMap<String, String>, terms: BTreeSet<String>) -> Result<(), String> {
    let canonical = terms.first().cloned().unwrap_or_default();
    for term in terms {
        if let Some((term, _)) = map.get_key_value(&term) {
            return Err(format!(
                "synonym term '{term}' appears in more than one group"
            ));
        }
        map.insert(term, canonical.clone());
    }
    Ok(())
}

fn merge_group(map: &mut BTreeMap<String, String>, terms: BTreeSet<String>) {
    if terms.len() < 2 {
        return;
    }
    let groups = terms
        .iter()
        .filter_map(|term| map.get(term).cloned())
        .collect::<BTreeSet<_>>();
    let canonical = terms
        .iter()
        .chain(&groups)
        .min()
        .cloned()
        .unwrap_or_default();
    if !groups.is_empty() {
        for mapped in map.values_mut() {
            if groups.contains(mapped) {
                mapped.clone_from(&canonical);
            }
        }
    }
    map.extend(terms.into_iter().map(|term| (term, canonical.clone())));
}
