use super::*;

impl Default for WorldSystemGraph {
    fn default() -> Self {
        use Stage::*;
        use SystemSpec as S;
        use Task::*;
        let mut graph = SystemGraph::default();
        let mut add = |spec, stage, task| graph.add(spec, Node::new(stage, task));
        add(
            S::new("PhysicsReceive").writes(&["PhysicsOutput"]),
            Receive,
            Engine(EngineRuntime::receive_physics),
        );
        add(
            S::new("PhysicsFeedback")
                .after(&["PhysicsReceive"])
                .reads(&["PhysicsOutput"])
                .writes(&["Queries", "Impacts"]),
            Other,
            Engine(EngineRuntime::publish_feedback),
        );
        add(
            S::new("PhysicsWriteback")
                .after(&["PhysicsReceive"])
                .reads(&["PhysicsOutput"])
                .writes(&["Transforms", "Display", "PhysicsInput"]),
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
                .reads(&["Transforms"])
                .writes(&["Residency"]),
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
                .reads(&["Residency", "MoverComponent", "AgentPolicy"])
                .writes(&["ActiveAgents"]),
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
                .reads(&["ActiveAgents", "PhysicsOutput"])
                .writes(&["PhysicsInput", "BodyBindings"]),
            Streaming,
            Engine(EngineRuntime::bind_bodies),
        );
        add(
            S::new("SceneQuery")
                .after(&["PhysicsBindings"])
                .reads(&["PhysicsInput"])
                .writes(&["Queries"]),
            Query,
            Engine(EngineRuntime::sync_queries),
        );
        add(
            S::new("PreMovement")
                .after(&["SceneQuery"])
                .reads(&["Queries"]),
            SceneJobs,
            Components(Phase::PreMovement),
        );
        add(
            S::new("NpcMover")
                .after(&["PreMovement"])
                .reads(&[
                    "BodyBindings",
                    "ActiveAgents",
                    "Queries",
                    "Impacts",
                    "SkeletonComponent",
                ])
                .writes(&[
                    "MoverComponent",
                    "UafInstance",
                    "AgentController",
                    "Transforms",
                    "Display",
                    "PhysicsInput",
                    "Motion",
                ]),
            Movement,
            Engine(EngineRuntime::move_agents),
        );
        add(
            S::new("CharacterQueries")
                .after(&["NpcMover"])
                .reads(&["PhysicsInput"])
                .writes(&["Queries"]),
            Query,
            Engine(EngineRuntime::sync_query_edits),
        );
        add(
            S::new("Animation").after(&["CharacterQueries"]),
            Animation,
            Components(Phase::Animation),
        );
        add(
            S::new("EvaluateAnimation")
                .after(&["Animation"])
                .reads(&[
                    "Motion",
                    "SkeletonComponent",
                    "MeshComponent",
                    "AssemblyComponent",
                    "SkinComponent",
                    "BoneSocketAttachment",
                    "BoneCollider",
                ])
                .writes(&["Poses", "UafInstance", "AnimationEvents"]),
            Animation,
            Engine(EngineRuntime::evaluate_animation),
        );
        add(
            S::new("PhysicalPose")
                .after(&["EvaluateAnimation"])
                .reads(&["Poses"])
                .writes(&["Transforms", "PhysicsInput", "SkinPalette", "UafInstance"]),
            Animation,
            Engine(EngineRuntime::publish_poses),
        );
        // After sealing the inputs, the solver may overlap sockets, migration and extraction.
        add(
            S::new("BoneQueries")
                .after(&["PhysicalPose"])
                .reads(&["PhysicsInput"])
                .writes(&["Queries"]),
            Query,
            Engine(EngineRuntime::sync_query_edits),
        );
        add(
            S::new("PhysicsSimulation")
                .after(&["BoneQueries"])
                .reads(&["PhysicsInput"])
                // A debugger single step also joins the solver and publishes its state.
                .writes(&[
                    "NextPhysicsOutput",
                    "PhysicsOutput",
                    "Queries",
                    "Impacts",
                    "Transforms",
                    "Display",
                ]),
            Other,
            Engine(EngineRuntime::submit_physics),
        );
        add(
            S::new("AnimationPostPhysics")
                .after(&["PhysicalPose", "PhysicsSimulation"])
                .reads(&["Poses", "PhysicsOutput"])
                .writes(&["SkinPalette", "UafInstance"]),
            Animation,
            Engine(EngineRuntime::finalize_post_physics_animation),
        );
        add(
            S::new("BoneSockets")
                .after(&["AnimationPostPhysics"])
                .reads(&["SkinPalette"])
                .writes(&["Transforms", "Display"]),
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
                .reads(&["Transforms"])
                .writes(&["SpatialIndex"]),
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
                .reads(&["SkinPalette", "Display", "SpatialIndex"])
                .writes(&["RenderSnapshot"]),
            Extraction,
            Engine(EngineRuntime::extract_render_snapshot),
        );
        add(
            S::new("EndFrame").after(&["ExtractSnapshot"]),
            Extraction,
            Components(Phase::EndFrame),
        );
        Self {
            graph,
            costs: Vec::new(),
            batches: OnceLock::new(),
        }
    }
}
