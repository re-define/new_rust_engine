use super::*;

#[test]
fn only_exact_uniform_color_multipliers_skip_interpretation() -> Result<()> {
    let mut graph = MaterialGraph {
        nodes: vec![
            Node::Input(Input::Base),
            Node::Input(Input::Parameter),
            Node::Constant([0.5; 4]),
            Node::Mul(1, 2),
            Node::Mul(3, 0),
        ],
        color: Some(4),
        ..Default::default()
    };
    let p = graph.compile()?;
    for param in [[1.; 4], [2., 0.25, 0.5, 0.]] {
        let k = p.base_multiplier(param).unwrap();
        let base = [0.6, 0.7, 0.3, 1.];
        let expected = p.evaluate(false, |i| {
            if matches!(i, Input::Base) {
                base
            } else {
                param
            }
        })[0]
            .unwrap();
        assert_eq!(std::array::from_fn::<_, 4, _>(|i| base[i] * k[i]), expected);
    }
    graph.emission = Some(2);
    assert_eq!(graph.compile()?.base_multiplier([1.; 4]), None);
    graph.emission = None;
    for source in [Input::Detail, Input::Uv, Input::Base] {
        graph.nodes[1] = Node::Input(source);
        assert_eq!(graph.compile()?.base_multiplier([1.; 4]), None);
    }
    Ok(())
}

#[test]
fn folds_constants_removes_unused_registers_and_slices_visibility() -> Result<()> {
    let graph = MaterialGraph {
        nodes: vec![
            Node::Constant([0.25; 4]),
            Node::Add(0, 0),
            Node::Input(Input::Albedo),
            Node::Input(Input::Detail),
            Node::Input(Input::Coverage),
            Node::Mix(2, 3, 1),
            Node::Channel(5, 2),
            Node::Mul(4, 1),
            Node::Input(Input::Emission),
        ],
        color: Some(5),
        properties: Some(6),
        opacity: Some(7),
        ..Default::default()
    };
    let code = graph.compile()?;
    let eval = |i| match i {
        Input::Albedo => [1., 0., 0.5, 1.],
        Input::Detail => [0., 1., 1., 1.],
        Input::Coverage => [0.8; 4],
        _ => unreachable!(),
    };
    assert_eq!(code.words[0][0], 7);
    assert_eq!(code.texture_mask(), 5);
    assert_eq!(code.words[code.visibility_offset() as usize][0], 3);
    assert_eq!(
        code.evaluate(false, eval),
        [
            Some([0.5, 0.5, 0.75, 1.]),
            Some([0.75; 4]),
            None,
            Some([0.4; 4])
        ]
    );
    assert_eq!(
        code.evaluate(true, eval),
        [None, None, None, Some([0.4; 4])]
    );
    Ok(())
}

#[test]
fn rejects_cycles_bad_channels_missing_nodes_and_invalid_opacity() {
    for node in [
        Node::Add(0, 0),
        Node::Input(Input::Detail),
        Node::Channel(1, 5),
        Node::Saturate(9),
        Node::Constant([f32::INFINITY; 4]),
    ] {
        assert!(
            MaterialGraph {
                nodes: vec![node, Node::Constant([1.; 4])],
                opacity: Some(0),
                ..Default::default()
            }
            .compile()
            .is_err()
        );
    }
    let mut nodes = vec![Node::Input(Input::Uv)];
    nodes.extend((0..MAX_REGISTERS).map(Node::Saturate));
    assert!(
        MaterialGraph {
            nodes,
            color: Some(MAX_REGISTERS),
            ..Default::default()
        }
        .compile()
        .is_err()
    );
    let invalid_layer = OpticalLayers {
        transmission: f32::NAN,
        ..Default::default()
    };
    assert!(invalid_layer.validate().is_err());
}
