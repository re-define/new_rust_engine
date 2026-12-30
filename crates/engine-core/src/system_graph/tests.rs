use super::*;

#[test]
fn extending_a_group_keeps_data_and_order_edges_without_serializing_it() -> Result<()> {
    let mut g = SystemGraph::default();
    g.add(SystemSpec::new("write").writes(&["x"]), ());
    g.add(SystemSpec::new("read").reads(&["x"]), ());
    g.add(SystemSpec::new("other"), ());
    g.add(SystemSpec::new("end"), ());
    g.constrain("read", "end");
    g.preserve_dependencies()?;
    g.add(SystemSpec::new("hook").before(&["write"]), ());
    let plan = g.plan()?;
    assert_eq!(plan.levels, [1, 2, 0, 3, 0]);
    g.preserve_dependencies()?;
    g.add(
        SystemSpec::new("bad").after(&["end"]).before(&["write"]),
        (),
    );
    assert!(g.plan().unwrap_err().to_string().contains("cycle"));
    Ok(())
}

#[test]
fn insert_between_declared_systems_and_find_hazards() -> Result<()> {
    let specs = [
        SystemSpec::new("build").writes(&["query"]),
        SystemSpec::new("move").reads(&["query"]),
        SystemSpec::new("sense")
            .reads(&["query"])
            .before(&["move"])
            .after(&["build"]),
        SystemSpec::new("ai").reads(&["query"]),
        SystemSpec::new("rebuild").writes(&["query"]),
    ];
    let plan = SystemPlan::compile(&specs)?;
    assert_eq!(plan.order, [0, 2, 1, 3, 4]);
    assert_eq!(plan.levels, [0, 2, 1, 1, 3]);
    assert_eq!(plan.dependencies.predecessors(4), [0, 2, 1, 3]);
    let graph = plan.describe(&specs, "World");
    assert!(
        graph
            .edges
            .iter()
            .any(|e| e.from == 0 && e.to == 1 && e.label == "query")
    );
    Ok(())
}

#[test]
fn diagnose_only_the_cycle() {
    let a = SystemSpec::new("A");
    let b = SystemSpec::new("B");
    assert!(SystemPlan::compile(&[a, a]).is_err());
    assert!(SystemPlan::compile(&[b.before(&["missing"])]).is_err());
    let error = SystemPlan::compile(&[
        SystemSpec::new("other").after(&["A"]),
        a.after(&["B"]),
        b.after(&["A"]),
    ])
    .unwrap_err()
    .to_string();
    assert!(error.contains("A") && error.contains("B") && !error.contains("other"));
    assert!(SystemPlan::compile(&[a.before(&["A"])]).is_err());
}

#[test]
fn read_read_can_overlap_and_in_place_access_does_not_cycle() {
    let mut deps = Dependencies::new(5);
    let mut res = AccessHistory::default();
    for (i, write) in [
        (0, true),
        (1, false),
        (2, false),
        (2, true),
        (2, false),
        (3, false),
        (4, false),
    ] {
        res.access(&mut deps, i, write);
    }
    assert_eq!(deps.predecessors(2), [0, 1]);
    assert_eq!(deps.predecessors(3), [2]);
    assert_eq!(deps.predecessors(4), [2]);
    assert_eq!(deps.levels(&deps.order().unwrap()), [0, 1, 2, 3, 3]);
}
