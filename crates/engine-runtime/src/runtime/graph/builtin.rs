use super::*;
use engine_core::system_graph::GraphProduct;

macro_rules! define_world_products {
    ($( $name:ident => $str:literal );* $(;)?) => {
        $(
            #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
            pub struct $name;
            impl GraphProduct for $name {
                const NAME: &'static str = $str;
            }
        )*
    };
}

/// Compile-time typed logical product tokens for [`WorldSystemGraph`].
pub mod wprod {
    use super::*;

    define_world_products! {
        PhysicsOutput       => "PhysicsOutput";
        PhysicsInput        => "PhysicsInput";
        NextPhysicsOutput   => "NextPhysicsOutput";
        Queries             => "Queries";
        Impacts             => "Impacts";
        Transforms          => "Transforms";
        Display             => "Display";
        Residency           => "Residency";
        MoverComponent      => "MoverComponent";
        AgentPolicy         => "AgentPolicy";
        ActiveAgents        => "ActiveAgents";
        BodyBindings        => "BodyBindings";
        SkeletonComponent   => "SkeletonComponent";
        UafInstance         => "UafInstance";
        AgentController     => "AgentController";
        Motion              => "Motion";
        MeshComponent       => "MeshComponent";
        AssemblyComponent   => "AssemblyComponent";
        SkinComponent       => "SkinComponent";
        BoneSocketAttachment => "BoneSocketAttachment";
        BoneCollider        => "BoneCollider";
        Poses               => "Poses";
        AnimationEvents     => "AnimationEvents";
        SkinPalette         => "SkinPalette";
        SpatialIndex        => "SpatialIndex";
        RenderSnapshot      => "RenderSnapshot";
        FrameTime           => "FrameTime";
        CelestialFrame      => "CelestialFrame";
        LightComponent      => "LightComponent";
    }
}

impl Default for WorldSystemGraph {
    fn default() -> Self {
        use Stage::*;
        use SystemSpec as S;
        use Task::*;
        let mut graph = SystemGraph::default();
        let mut add = |spec, stage, task| graph.add(spec, Node::new(stage, task));
        add(
            S::new("PhysicsReceive").writes(&[wprod::PhysicsOutput::NAME]),
            Receive,
            Engine(EngineRuntime::receive_physics),
        );
        add(
            S::new("PhysicsFeedback")
                .after(&["PhysicsReceive"])
                .reads(&[wprod::PhysicsOutput::NAME])
                .writes(&[wprod::Queries::NAME, wprod::Impacts::NAME]),
            Other,
            Engine(EngineRuntime::publish_feedback),
        );
        add(
            S::new("PhysicsWriteback")
                .after(&["PhysicsReceive"])
                .reads(&[wprod::PhysicsOutput::NAME])
                .writes(&[
                    wprod::Transforms::NAME,
                    wprod::Display::NAME,
                    wprod::PhysicsInput::NAME,
                ]),
            Other,
            Engine(EngineRuntime::writeback_physics),
        );
        add(
            S::new("PostPhysics").after(&["PhysicsFeedback", "PhysicsWriteback"]),
            Other,
            Components(Phase::PostPhysics),
        );
        add(
            S::new("PreStreaming").after(&["PostPhysics"]),
            Streaming,
            Components(Phase::PreStreaming),
        );
        add(
            S::new("WorldStreaming")
                .after(&["PreStreaming"])
                .reads(&[wprod::Transforms::NAME])
                .writes(&[wprod::Residency::NAME]),
            Streaming,
            Engine(EngineRuntime::stream_world),
        );
        add(
            S::new("StreamingCommit").after(&["WorldStreaming"]),
            Streaming,
            Components(Phase::StreamingCommit),
        );
        add(
            S::new("AgentActivity")
                .after(&["StreamingCommit"])
                .reads(&[
                    wprod::Residency::NAME,
                    wprod::MoverComponent::NAME,
                    wprod::AgentPolicy::NAME,
                ])
                .writes(&[wprod::ActiveAgents::NAME]),
            Streaming,
            Engine(EngineRuntime::refresh_agents),
        );
        add(
            S::new("PreSimulation").after(&["AgentActivity"]),
            Streaming,
            Components(Phase::PreSimulation),
        );
        add(
            S::new("FixedSimulation").after(&["PreSimulation"]),
            Streaming,
            Components(Phase::FixedSimulation),
        );
        add(
            S::new("PhysicsBindings")
                .after(&["FixedSimulation"])
                .reads(&[wprod::ActiveAgents::NAME, wprod::PhysicsOutput::NAME])
                .writes(&[wprod::PhysicsInput::NAME, wprod::BodyBindings::NAME]),
            Streaming,
            Engine(EngineRuntime::bind_bodies),
        );
        add(
            S::new("SceneQuery")
                .after(&["PhysicsBindings"])
                .reads(&[wprod::PhysicsInput::NAME])
                .writes(&[wprod::Queries::NAME]),
            Query,
            Engine(EngineRuntime::sync_queries),
        );
        add(
            S::new("PreMovement")
                .after(&["SceneQuery"])
                .reads(&[wprod::Queries::NAME]),
            SceneJobs,
            Components(Phase::PreMovement),
        );
        add(
            S::new("NpcMover")
                .after(&["PreMovement"])
                .reads(&[
                    wprod::BodyBindings::NAME,
                    wprod::ActiveAgents::NAME,
                    wprod::Queries::NAME,
                    wprod::Impacts::NAME,
                    wprod::SkeletonComponent::NAME,
                ])
                .writes(&[
                    wprod::MoverComponent::NAME,
                    wprod::UafInstance::NAME,
                    wprod::AgentController::NAME,
                    wprod::Transforms::NAME,
                    wprod::Display::NAME,
                    wprod::PhysicsInput::NAME,
                    wprod::Motion::NAME,
                ]),
            Movement,
            Engine(EngineRuntime::move_agents),
        );
        add(
            S::new("CharacterQueries")
                .after(&["NpcMover"])
                .reads(&[wprod::PhysicsInput::NAME])
                .writes(&[wprod::Queries::NAME]),
            Query,
            Engine(EngineRuntime::sync_query_edits),
        );
        add(
            S::new("Animation").after(&["CharacterQueries"]),
            Animation,
            Components(Phase::Animation),
        );
        // Live UAF PrePhysics evaluation & PostPhysics finalization nodes are registered below
        // through the compiled `UafModule::default_character()` TickGroup + dependency protocol.
        add(
            S::new("EvaluateAnimation")
                .after(&["Animation"])
                .reads(&[
                    wprod::Motion::NAME,
                    wprod::SkeletonComponent::NAME,
                    wprod::MeshComponent::NAME,
                    wprod::AssemblyComponent::NAME,
                    wprod::SkinComponent::NAME,
                    wprod::BoneSocketAttachment::NAME,
                    wprod::BoneCollider::NAME,
                ])
                .writes(&[
                    wprod::Poses::NAME,
                    wprod::UafInstance::NAME,
                    wprod::AnimationEvents::NAME,
                ]),
            Animation,
            Engine(EngineRuntime::evaluate_animation),
        );
        add(
            S::new("PhysicalPose")
                .after(&["EvaluateAnimation"])
                .reads(&[wprod::Poses::NAME])
                .writes(&[
                    wprod::Transforms::NAME,
                    wprod::PhysicsInput::NAME,
                    wprod::SkinPalette::NAME,
                    wprod::UafInstance::NAME,
                ]),
            Animation,
            Engine(EngineRuntime::publish_poses),
        );
        // After sealing the inputs, the solver may overlap sockets, migration and extraction.
        add(
            S::new("BoneQueries")
                .after(&["PhysicalPose"])
                .reads(&[wprod::PhysicsInput::NAME])
                .writes(&[wprod::Queries::NAME]),
            Query,
            Engine(EngineRuntime::sync_query_edits),
        );
        add(
            S::new("PhysicsSimulation")
                .after(&["BoneQueries"])
                .reads(&[wprod::PhysicsInput::NAME])
                // A debugger single step also joins the solver and publishes its state.
                .writes(&[
                    wprod::NextPhysicsOutput::NAME,
                    wprod::PhysicsOutput::NAME,
                    wprod::Queries::NAME,
                    wprod::Impacts::NAME,
                    wprod::Transforms::NAME,
                    wprod::Display::NAME,
                ]),
            Other,
            Engine(EngineRuntime::submit_physics),
        );
        add(
            S::new("AnimationPostPhysics")
                .after(&["PhysicalPose"])
                .reads(&[wprod::Poses::NAME, wprod::PhysicsOutput::NAME])
                .writes(&[wprod::SkinPalette::NAME, wprod::UafInstance::NAME]),
            Animation,
            Engine(EngineRuntime::finalize_post_physics_animation),
        );
        add(
            S::new("BoneSockets")
                .reads(&[wprod::SkinPalette::NAME])
                .writes(&[wprod::Transforms::NAME, wprod::Display::NAME]),
            Animation,
            Engine(EngineRuntime::attach_sockets),
        );
        add(
            S::new("LateTransform").after(&["BoneSockets"]),
            Migration,
            Components(Phase::LateTransform),
        );
        add(
            S::new("Migration")
                .after(&["LateTransform"])
                .reads(&[wprod::Transforms::NAME])
                .writes(&[wprod::SpatialIndex::NAME]),
            Migration,
            Engine(EngineRuntime::migrate),
        );
        add(
            S::new("RenderExtraction").after(&["Migration", "PhysicsSimulation"]),
            Extraction,
            Components(Phase::RenderExtraction),
        );
        add(
            S::new("ExtractSnapshot")
                .after(&["RenderExtraction"])
                .reads(&[
                    wprod::SkinPalette::NAME,
                    wprod::Display::NAME,
                    wprod::SpatialIndex::NAME,
                ])
                .writes(&[wprod::RenderSnapshot::NAME]),
            Extraction,
            Engine(EngineRuntime::extract_render_snapshot),
        );
        add(
            S::new("EndFrame").after(&["ExtractSnapshot"]),
            Extraction,
            Components(Phase::EndFrame),
        );

        let mut world_graph = Self {
            graph,
            costs: Vec::new(),
            batches: OnceLock::new(),
        };
        // Anchor live `EvaluateAnimation` (`PrePhysics`) and `AnimationPostPhysics` (`PostPhysics`)
        // directly from `UafModule::default_character()`'s compiled TickGroup & event dependencies!
        let uaf_module = engine_uaf::UafModule::default_character();
        world_graph
            .apply_uaf_event_constraints(
                "EvaluateAnimation",
                &uaf_module,
                engine_uaf::ModuleEventKind::PRE_PHYSICS,
            )
            .expect("built-in UAF PrePhysics constraints valid");
        world_graph
            .apply_uaf_event_constraints(
                "AnimationPostPhysics",
                &uaf_module,
                engine_uaf::ModuleEventKind::POST_PHYSICS,
            )
            .expect("built-in UAF PostPhysics constraints valid");
        world_graph
    }
}
