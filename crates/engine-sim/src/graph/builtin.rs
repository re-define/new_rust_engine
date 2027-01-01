use super::*;
use engine_core::system_graph::{GraphProduct, GraphSystem};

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

macro_rules! define_world_systems {
    ($( $name:ident => $str:literal );* $(;)?) => {
        $(
            #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
            pub struct $name;
            impl GraphSystem for $name {
                const NAME: &'static str = $str;
            }
        )*
    };
}

/// Compile-time typed built-in node labels for [`WorldSystemGraph`].
pub mod wsys {
    use super::*;

    define_world_systems! {
        PhysicsReceive       => "PhysicsReceive";
        PhysicsFeedback      => "PhysicsFeedback";
        PhysicsWriteback     => "PhysicsWriteback";
        PostPhysics          => "PostPhysics";
        PreStreaming         => "PreStreaming";
        WorldStreaming       => "WorldStreaming";
        StreamingCommit      => "StreamingCommit";
        AgentActivity        => "AgentActivity";
        PreSimulation        => "PreSimulation";
        FixedSimulation      => "FixedSimulation";
        PhysicsBindings      => "PhysicsBindings";
        SceneQuery           => "SceneQuery";
        PreMovement          => "PreMovement";
        NpcMover             => "NpcMover";
        CharacterQueries     => "CharacterQueries";
        Animation            => "Animation";
        EvaluateAnimation    => "EvaluateAnimation";
        PhysicalPose         => "PhysicalPose";
        BoneQueries          => "BoneQueries";
        PhysicsSimulation    => "PhysicsSimulation";
        AnimationPostPhysics => "AnimationPostPhysics";
        BoneSockets          => "BoneSockets";
        LateTransform        => "LateTransform";
        Migration            => "Migration";
        RenderExtraction     => "RenderExtraction";
        ExtractSnapshot      => "ExtractSnapshot";
        EndFrame             => "EndFrame";
    }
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
        AnimationModule     => "AnimationModule";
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
            S::new(wsys::PhysicsReceive::NAME).writes(&[wprod::PhysicsOutput::NAME]),
            Receive,
            Engine(BuiltinStep::PhysicsReceive),
        );
        add(
            S::new(wsys::PhysicsFeedback::NAME)
                .after(&[wsys::PhysicsReceive::NAME])
                .reads(&[wprod::PhysicsOutput::NAME])
                .writes(&[wprod::Queries::NAME, wprod::Impacts::NAME]),
            Other,
            Engine(BuiltinStep::PhysicsFeedback),
        );
        add(
            S::new(wsys::PhysicsWriteback::NAME)
                .after(&[wsys::PhysicsReceive::NAME])
                .reads(&[wprod::PhysicsOutput::NAME])
                .writes(&[
                    wprod::Transforms::NAME,
                    wprod::Display::NAME,
                    wprod::PhysicsInput::NAME,
                ]),
            Other,
            Engine(BuiltinStep::PhysicsWriteback),
        );
        add(
            S::new(wsys::PostPhysics::NAME)
                .after(&[wsys::PhysicsFeedback::NAME, wsys::PhysicsWriteback::NAME]),
            Other,
            Components(Phase::PostPhysics),
        );
        add(
            S::new(wsys::PreStreaming::NAME).after(&[wsys::PostPhysics::NAME]),
            Streaming,
            Components(Phase::PreStreaming),
        );
        add(
            S::new(wsys::WorldStreaming::NAME)
                .after(&[wsys::PreStreaming::NAME])
                .reads(&[wprod::Transforms::NAME])
                .writes(&[wprod::Residency::NAME]),
            Streaming,
            Engine(BuiltinStep::WorldStreaming),
        );
        add(
            S::new(wsys::StreamingCommit::NAME).after(&[wsys::WorldStreaming::NAME]),
            Streaming,
            Components(Phase::StreamingCommit),
        );
        add(
            S::new(wsys::AgentActivity::NAME)
                .after(&[wsys::StreamingCommit::NAME])
                .reads(&[
                    wprod::Residency::NAME,
                    wprod::MoverComponent::NAME,
                    wprod::AgentPolicy::NAME,
                ])
                .writes(&[wprod::ActiveAgents::NAME]),
            Streaming,
            Engine(BuiltinStep::AgentActivity),
        );
        add(
            S::new(wsys::PreSimulation::NAME).after(&[wsys::AgentActivity::NAME]),
            Streaming,
            Components(Phase::PreSimulation),
        );
        add(
            S::new(wsys::FixedSimulation::NAME).after(&[wsys::PreSimulation::NAME]),
            Streaming,
            Components(Phase::FixedSimulation),
        );
        add(
            S::new(wsys::PhysicsBindings::NAME)
                .after(&[wsys::FixedSimulation::NAME])
                .reads(&[wprod::ActiveAgents::NAME, wprod::PhysicsOutput::NAME])
                .writes(&[wprod::PhysicsInput::NAME, wprod::BodyBindings::NAME]),
            Streaming,
            Engine(BuiltinStep::PhysicsBindings),
        );
        add(
            S::new(wsys::SceneQuery::NAME)
                .after(&[wsys::PhysicsBindings::NAME])
                .reads(&[wprod::PhysicsInput::NAME])
                .writes(&[wprod::Queries::NAME]),
            Query,
            Engine(BuiltinStep::SceneQuery),
        );
        add(
            S::new(wsys::PreMovement::NAME)
                .after(&[wsys::SceneQuery::NAME])
                .reads(&[wprod::Queries::NAME]),
            SceneJobs,
            Components(Phase::PreMovement),
        );
        add(
            S::new(wsys::NpcMover::NAME)
                .after(&[wsys::PreMovement::NAME])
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
            Engine(BuiltinStep::NpcMover),
        );
        add(
            S::new(wsys::CharacterQueries::NAME)
                .after(&[wsys::NpcMover::NAME])
                .reads(&[wprod::PhysicsInput::NAME])
                .writes(&[wprod::Queries::NAME]),
            Query,
            Engine(BuiltinStep::CharacterQueries),
        );
        add(
            S::new(wsys::Animation::NAME).after(&[wsys::CharacterQueries::NAME]),
            Animation,
            Components(Phase::Animation),
        );
        // Live UAF PrePhysics evaluation & PostPhysics finalization nodes are registered below
        // through the compiled `UafModule::default_character()` TickGroup + dependency protocol.
        add(
            S::new(wsys::EvaluateAnimation::NAME)
                .after(&[wsys::Animation::NAME])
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
                    wprod::AnimationModule::NAME,
                ]),
            Animation,
            Engine(BuiltinStep::EvaluateAnimation),
        );
        add(
            S::new(wsys::PhysicalPose::NAME)
                .after(&[wsys::EvaluateAnimation::NAME])
                .reads(&[wprod::Poses::NAME])
                .writes(&[
                    wprod::Transforms::NAME,
                    wprod::PhysicsInput::NAME,
                    wprod::SkinPalette::NAME,
                    wprod::UafInstance::NAME,
                ]),
            Animation,
            Engine(BuiltinStep::PhysicalPose),
        );
        // After sealing the inputs, the solver may overlap sockets, migration and extraction.
        add(
            S::new(wsys::BoneQueries::NAME)
                .after(&[wsys::PhysicalPose::NAME])
                .reads(&[wprod::PhysicsInput::NAME])
                .writes(&[wprod::Queries::NAME]),
            Query,
            Engine(BuiltinStep::CharacterQueries),
        );
        add(
            S::new(wsys::PhysicsSimulation::NAME)
                .after(&[wsys::BoneQueries::NAME])
                .reads(&[wprod::PhysicsInput::NAME])
                // A debugger single step also joins the solver and publishes its state.
                .writes(&[
                    wprod::AnimationModule::NAME,
                    wprod::NextPhysicsOutput::NAME,
                    wprod::PhysicsOutput::NAME,
                    wprod::Queries::NAME,
                    wprod::Impacts::NAME,
                    wprod::Transforms::NAME,
                    wprod::Display::NAME,
                ]),
            Other,
            Engine(BuiltinStep::PhysicsSimulation),
        );
        add(
            S::new(wsys::AnimationPostPhysics::NAME)
                .after(&[wsys::PhysicalPose::NAME])
                .reads(&[wprod::Poses::NAME, wprod::PhysicsOutput::NAME])
                .writes(&[
                    wprod::SkinPalette::NAME,
                    wprod::UafInstance::NAME,
                    wprod::AnimationModule::NAME,
                ]),
            Animation,
            Engine(BuiltinStep::AnimationPostPhysics),
        );
        add(
            S::new(wsys::BoneSockets::NAME)
                .reads(&[wprod::SkinPalette::NAME])
                .writes(&[wprod::Transforms::NAME, wprod::Display::NAME]),
            Animation,
            Engine(BuiltinStep::BoneSockets),
        );
        add(
            S::new(wsys::LateTransform::NAME).after(&[wsys::BoneSockets::NAME]),
            Migration,
            Components(Phase::LateTransform),
        );
        add(
            S::new(wsys::Migration::NAME)
                .after(&[wsys::LateTransform::NAME])
                .reads(&[wprod::Transforms::NAME])
                .writes(&[wprod::SpatialIndex::NAME]),
            Migration,
            Engine(BuiltinStep::Migration),
        );
        add(
            S::new(wsys::RenderExtraction::NAME)
                .after(&[wsys::Migration::NAME, wsys::PhysicsSimulation::NAME]),
            Extraction,
            Components(Phase::RenderExtraction),
        );
        add(
            S::new(wsys::ExtractSnapshot::NAME)
                .after(&[wsys::RenderExtraction::NAME])
                .reads(&[
                    wprod::Residency::NAME,
                    wprod::LightComponent::NAME,
                    wprod::MeshComponent::NAME,
                    wprod::AssemblyComponent::NAME,
                    wprod::SkinComponent::NAME,
                    wprod::SkinPalette::NAME,
                    wprod::Display::NAME,
                    wprod::SpatialIndex::NAME,
                ])
                .writes(&[wprod::RenderSnapshot::NAME]),
            Extraction,
            Engine(BuiltinStep::ExtractSnapshot),
        );
        add(
            S::new(wsys::EndFrame::NAME).after(&[wsys::ExtractSnapshot::NAME]),
            Extraction,
            Components(Phase::EndFrame),
        );

        let mut world_graph = Self {
            graph,
            costs: Vec::new(),
            batches: OnceLock::new(),
            dispatch: None,
        };
        // Anchor live `EvaluateAnimation` (`PrePhysics`) and `AnimationPostPhysics` (`PostPhysics`)
        // directly from `UafModule::default_character()`'s compiled TickGroup & event dependencies!
        let uaf_module = engine_uaf::UafModule::default_character();
        world_graph
            .apply_uaf_event_constraints(
                wsys::EvaluateAnimation::NAME,
                &uaf_module,
                engine_uaf::ModuleEventKind::PRE_PHYSICS,
            )
            .expect("built-in UAF PrePhysics constraints valid");
        world_graph
            .apply_uaf_event_constraints(
                wsys::AnimationPostPhysics::NAME,
                &uaf_module,
                engine_uaf::ModuleEventKind::POST_PHYSICS,
            )
            .expect("built-in UAF PostPhysics constraints valid");
        world_graph
    }
}
