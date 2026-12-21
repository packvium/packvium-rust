//! The request's policy rules as the reference resolves them, and the per-container check they
//! drive (docs/POLICY-RULES.md).
//!
//! A second implementation of the resolution rather than a call into the engine's own: a
//! validator that resolved the rule set with the engine's code would agree with it by
//! construction, including when both are wrong.

use std::collections::{BTreeMap, BTreeSet};

use super::json::{Json, NULL, Ordered, Res};
use super::spec::{ContainerSpec, ItemSpec};
use super::{Issue, Label};

const SHIPMENT_FACTS: [&str; 4] = ["facility", "customer", "carrier", "service"];

/// One rule form, read from a rule an engine would admit.
#[derive(Clone, Debug, PartialEq)]
enum Form {
    SeparateTags {
        tag: String,
        from_tag: String,
    },
    RequireContainerTag {
        item_tag: String,
        container_tag: String,
    },
    LimitTagPerContainer {
        tag: String,
        max: i128,
    },
}

/// A readable rule. `source` is the rule as the request wrote it, for the unpacked-reason
/// proofs that read the `require_container_tag` rules as JSON.
#[derive(Clone, Debug)]
pub(crate) struct PolicyRule {
    id: String,
    version: i128,
    effective_at: i128,
    priority: i128,
    applies_to: Vec<(String, String)>,
    form: Form,
    source: Json,
}

/// `value[key]`, or null when `value` is not an object or lacks the key.
fn member<'a>(value: &'a Json, key: &str) -> &'a Json {
    match value {
        Json::Dict(pairs) => pairs
            .iter()
            .find(|(name, _)| name == key)
            .map_or(&NULL, |(_, member)| member),
        _ => &NULL,
    }
}

/// `isinstance(value, int) and not isinstance(value, bool) and value >= minimum`.
fn whole(value: &Json, minimum: i128) -> Option<i128> {
    match value {
        Json::Int(number) if *number >= minimum => Some(*number),
        _ => None,
    }
}

fn non_empty_text(value: &Json) -> Option<String> {
    match value {
        Json::Str(text) if !text.is_empty() => Some(text.clone()),
        _ => None,
    }
}

/// A shipment's facts, or `None` when an engine would refuse them: absent or null is no fact.
fn shipment_facts(raw: &Json) -> Option<Vec<(String, String)>> {
    match raw {
        Json::Null => Some(Vec::new()),
        Json::Dict(pairs) => pairs
            .iter()
            .map(|(fact, value)| {
                SHIPMENT_FACTS
                    .contains(&fact.as_str())
                    .then(|| non_empty_text(value).map(|text| (fact.clone(), text)))
                    .flatten()
            })
            .collect(),
        _ => None,
    }
}

/// The form's body, when it holds exactly the form's two keys with readable values.
fn form_pair<'a>(raw: &'a Json, keys: [&str; 2]) -> Option<(&'a Json, &'a Json)> {
    let Json::Dict(pairs) = raw else {
        return None;
    };
    let names: BTreeSet<&str> = pairs.iter().map(|(key, _)| key.as_str()).collect();
    (names == keys.into_iter().collect()).then(|| (member(raw, keys[0]), member(raw, keys[1])))
}

fn read_form(rule: &Json) -> Option<Form> {
    let named: Vec<&str> = [
        "separate_tags",
        "require_container_tag",
        "limit_tag_per_container",
    ]
    .into_iter()
    .filter(|name| rule.has(name))
    .collect();
    let [name] = named.as_slice() else {
        return None;
    };
    let body = member(rule, name);
    match *name {
        "separate_tags" => {
            let (tag, from_tag) = form_pair(body, ["tag", "from_tag"])?;
            Some(Form::SeparateTags {
                tag: non_empty_text(tag)?,
                from_tag: non_empty_text(from_tag)?,
            })
        }
        "require_container_tag" => {
            let (item_tag, container_tag) = form_pair(body, ["item_tag", "container_tag"])?;
            Some(Form::RequireContainerTag {
                item_tag: non_empty_text(item_tag)?,
                container_tag: non_empty_text(container_tag)?,
            })
        }
        _ => {
            let (tag, max) = form_pair(body, ["tag", "max"])?;
            Some(Form::LimitTagPerContainer {
                tag: non_empty_text(tag)?,
                max: whole(max, 0)?,
            })
        }
    }
}

/// The rule as an engine would admit it, or `None` for one it would refuse: that one is
/// skipped, because the validator judges a result and no engine answers such a request.
fn read_rule(rule: &Json) -> Option<PolicyRule> {
    if !rule.is_dict() {
        return None;
    }
    Some(PolicyRule {
        id: non_empty_text(member(rule, "id"))?,
        version: whole(member(rule, "version"), 1)?,
        effective_at: whole(member(rule, "effective_at"), 0)?,
        priority: whole(member(rule, "priority"), 0)?,
        applies_to: shipment_facts(member(rule, "applies_to"))?,
        form: read_form(rule)?,
        source: rule.clone(),
    })
}

/// The participating policy rules, in citation order: highest priority first, then the
/// smallest id by code point. A policy without a readable `as_of` or `shipment` participates
/// no rule. `O(r log r)` for `r` declared rules.
pub(crate) fn resolve(request: &Json) -> Vec<PolicyRule> {
    let policy = member(request, "policy");
    let Json::List(declared) = member(policy, "rules") else {
        return Vec::new();
    };
    let (Some(as_of), Some(shipment)) = (
        whole(member(policy, "as_of"), 0),
        shipment_facts(member(policy, "shipment")),
    ) else {
        return Vec::new();
    };
    // Keyed by id: UTF-8 byte order is code-point order, so the map is already in id order.
    let mut latest: BTreeMap<String, PolicyRule> = BTreeMap::new();
    for rule in declared.iter().filter_map(read_rule) {
        let participates = rule.effective_at <= as_of
            && rule.applies_to.iter().all(|fact| shipment.contains(fact));
        let newer = latest.get(&rule.id).is_none_or(|current| {
            (rule.effective_at, rule.version) > (current.effective_at, current.version)
        });
        if participates && newer {
            latest.insert(rule.id.clone(), rule);
        }
    }
    let mut rules: Vec<PolicyRule> = latest.into_values().collect();
    rules.sort_by_key(|rule| std::cmp::Reverse(rule.priority));
    rules
}

/// The participating `require_container_tag` rules, as the request wrote them.
pub(crate) fn container_tag_rules(rules: &[PolicyRule]) -> Vec<Json> {
    rules
        .iter()
        .filter(|rule| matches!(rule.form, Form::RequireContainerTag { .. }))
        .map(|rule| rule.source.clone())
        .collect()
}

fn count_tagged(tag_sets: &[&BTreeSet<String>], tag: &str) -> usize {
    tag_sets.iter().filter(|tags| tags.contains(tag)).count()
}

/// Why one container's contents break `form`, or `None` when they keep it.
fn broken(
    form: &Form,
    tag_sets: &[&BTreeSet<String>],
    container_tags: &BTreeSet<String>,
) -> Option<String> {
    match form {
        Form::RequireContainerTag {
            item_tag,
            container_tag,
        } => {
            let holding = count_tagged(tag_sets, item_tag);
            (holding > 0 && !container_tags.contains(container_tag)).then(|| {
                format!(
                    "{holding} item(s) tagged {item_tag} in a container not tagged {container_tag}"
                )
            })
        }
        Form::SeparateTags { tag, from_tag } => {
            let both = tag_sets
                .iter()
                .filter(|tags| tags.contains(tag) && tags.contains(from_tag))
                .count();
            // Two different items, one carrying each tag. An item carrying both is not a pair
            // with itself, which is how the engine's constraint reads it too.
            (count_tagged(tag_sets, tag) * count_tagged(tag_sets, from_tag) > both)
                .then(|| format!("{tag} shares a container with {from_tag}"))
        }
        Form::LimitTagPerContainer { tag, max } => {
            let count = count_tagged(tag_sets, tag);
            (count as i128 > *max).then(|| format!("{count} item(s) tagged {tag} > max {max}"))
        }
    }
}

/// One issue per participating rule the container breaks, in citation order.
/// `O(r * m)` for `r` rules and `m` placements in the container.
pub(crate) fn check(
    packed: &Json,
    spec: &ContainerSpec,
    items: &Ordered<ItemSpec>,
    rules: &[PolicyRule],
    issues: &mut Vec<Issue>,
) -> Res<()> {
    if rules.is_empty() {
        return Ok(());
    }
    let none = BTreeSet::new();
    let mut tag_sets = Vec::new();
    for placement in packed.at("placements")?.list("placements")? {
        let item = items.get(placement.at("item_type")?)?;
        tag_sets.push(item.map_or(&none, |item| &item.tags));
    }
    let packed_id = Label::of(packed)?;
    for rule in rules {
        if let Some(why) = broken(&rule.form, &tag_sets, &spec.tags) {
            issues.push(Issue::new(
                "policy_rule_broken",
                format!("{packed_id}: {}@{}: {why}", rule.id, rule.version),
            ));
        }
    }
    packed_id.verify()
}

#[cfg(test)]
mod tests {
    use super::{Form, resolve};
    use crate::result_validation::json::Json;

    fn json(text: &str) -> Json {
        super::super::json::parse(text, "test").expect("test JSON parses")
    }

    fn ids(policy: &str) -> Vec<String> {
        let request = json(&format!(r#"{{"policy": {policy}}}"#));
        resolve(&request).into_iter().map(|rule| rule.id).collect()
    }

    const LIMIT: &str = r#""limit_tag_per_container": {"tag": "a", "max": 0}"#;

    /// A rule with readable header fields and the given form and extra fields.
    fn rule(id: &str, body: &str) -> String {
        format!(r#"{{"id": "{id}", "version": 1, "effective_at": 0, "priority": 0, {body}}}"#)
    }

    #[test]
    fn every_unreadable_rule_is_skipped() {
        let unreadable = [
            r#""not-a-rule""#.to_owned(),
            r#"{"id": "", "version": 1, "effective_at": 0, "priority": 0, "limit_tag_per_container": {"tag": "a", "max": 0}}"#.to_owned(),
            r#"{"id": "v0", "version": 0, "effective_at": 0, "priority": 0, "limit_tag_per_container": {"tag": "a", "max": 0}}"#.to_owned(),
            r#"{"id": "flag", "version": 1, "effective_at": 0, "priority": true, "limit_tag_per_container": {"tag": "a", "max": 0}}"#.to_owned(),
            rule("fact", &format!(r#"{LIMIT}, "applies_to": {{"planet": "mars"}}"#)),
            rule("empty-fact", &format!(r#"{LIMIT}, "applies_to": {{"carrier": ""}}"#)),
            rule("list-facts", &format!(r#"{LIMIT}, "applies_to": ["carrier"]"#)),
            rule("two-forms", r#""separate_tags": {"tag": "a", "from_tag": "b"}, "limit_tag_per_container": {"tag": "a", "max": 0}"#),
            rule("form-text", r#""separate_tags": "a""#),
            rule("extra-key", r#""separate_tags": {"tag": "a", "from_tag": "b", "note": "c"}"#),
            rule("empty-tag", r#""require_container_tag": {"item_tag": "", "container_tag": "b"}"#),
            rule("bad-max", r#""limit_tag_per_container": {"tag": "a", "max": -1}"#),
            rule("kept", LIMIT),
        ];
        let policy = format!(r#"{{"as_of": 5, "rules": [{}]}}"#, unreadable.join(", "));
        assert_eq!(ids(&policy), ["kept"]);
    }

    #[test]
    fn a_policy_without_readable_as_of_rules_or_shipment_has_no_rule() {
        let kept = rule("kept", LIMIT);
        assert!(ids(&format!(r#"{{"rules": [{kept}]}}"#)).is_empty());
        assert!(ids(&format!(r#"{{"as_of": 0, "rules": {{"r": {kept}}}}}"#)).is_empty());
        assert!(
            ids(&format!(
                r#"{{"as_of": 0, "shipment": "x", "rules": [{kept}]}}"#
            ))
            .is_empty()
        );
        assert!(ids("null").is_empty());
    }

    #[test]
    fn the_newest_participating_version_wins_and_priority_orders_the_citations() {
        let rules = [
            r#"{"id": "b", "version": 1, "effective_at": 0, "priority": 0, "separate_tags": {"tag": "a", "from_tag": "b"}}"#,
            r#"{"id": "b", "version": 2, "effective_at": 0, "priority": 0, "separate_tags": {"tag": "a", "from_tag": "c"}}"#,
            r#"{"id": "b", "version": 9, "effective_at": 9, "priority": 0, "separate_tags": {"tag": "a", "from_tag": "d"}}"#,
            r#"{"id": "a", "version": 1, "effective_at": 0, "priority": 0, "require_container_tag": {"item_tag": "a", "container_tag": "b"}}"#,
            r#"{"id": "z", "version": 1, "effective_at": 0, "priority": 7, "limit_tag_per_container": {"tag": "a", "max": 1}, "applies_to": {"carrier": "ups"}}"#,
            r#"{"id": "other", "version": 1, "effective_at": 0, "priority": 9, "limit_tag_per_container": {"tag": "a", "max": 1}, "applies_to": {"carrier": "dhl"}}"#,
        ];
        let request = json(&format!(
            r#"{{"policy": {{"as_of": 5, "shipment": {{"carrier": "ups"}}, "rules": [{}]}}}}"#,
            rules.join(", ")
        ));
        let resolved = resolve(&request);
        let cited: Vec<&str> = resolved.iter().map(|rule| rule.id.as_str()).collect();
        assert_eq!(cited, ["z", "a", "b"]);
        assert_eq!(
            resolved[2].form,
            Form::SeparateTags {
                tag: "a".to_owned(),
                from_tag: "c".to_owned()
            }
        );
        assert_eq!(super::container_tag_rules(&resolved).len(), 1);
    }
}
