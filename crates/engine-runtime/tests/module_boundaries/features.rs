//! Check declared ways to activate sensitive features. Cargo's unified feature
//! selection for a workspace build would mask which package requested them.
use super::{Dependency, Package};
use std::collections::BTreeSet;

fn expand<'a>(package: &'a Package, feature: &'a str) -> BTreeSet<&'a str> {
    let mut visited = BTreeSet::new();
    let mut pending = vec![feature];
    while let Some(name) = pending.pop() {
        if visited.insert(name)
            && let Some(members) = package.features.get(name)
        {
            pending.extend(members.iter().map(String::as_str));
        }
    }
    visited
}

pub(super) fn all(package: &Package) -> BTreeSet<&str> {
    package
        .features
        .values()
        .flatten()
        .map(String::as_str)
        .collect()
}

pub(super) fn requested<'a>(
    active: &BTreeSet<&'a str>,
    dep: &'a Dependency,
    target: &'a Package,
) -> BTreeSet<&'a str> {
    // Feature forwarding uses the local dependency key, including the weak
    // "key?/feature" form. Check optional edges even when inactive today.
    let forwarded = active.iter().copied().filter_map(|member| {
        let (key, name) = member.split_once('/')?;
        (key.trim_end_matches('?') == dep.key()).then_some(name)
    });
    dep.features
        .iter()
        .map(String::as_str)
        .chain(dep.uses_default_features.then_some("default"))
        .chain(forwarded)
        .flat_map(|name| expand(target, name))
        .collect()
}

pub(super) fn gated_by(host: &Package, dep: &Dependency, gate: &str) -> bool {
    let activates = |member: &&str| {
        member.strip_prefix("dep:") == Some(dep.key())
            || member
                .split_once('/')
                .is_some_and(|(key, _)| key == dep.key())
    };
    // A weak forward cannot switch on an optional dependency by itself.
    dep.optional
        && expand(host, gate).iter().any(activates)
        && host.features.keys().all(|name| {
            let members = expand(host, name);
            members.contains(gate) || !members.iter().any(activates)
        })
}
