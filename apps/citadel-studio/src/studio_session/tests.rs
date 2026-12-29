use super::*;
use std::fs;
use ui_cmd::{ResolveSceneSwitch, SwitchChoice};

fn with_project(
    name: &str,
    run: impl FnOnce(&mut StudioSession, &Path) -> Result<()>,
) -> Result<()> {
    let temp = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp");
    fs::create_dir_all(&temp)?;
    let root = temp.join(format!("studio-{name}-{}", std::process::id()));
    fs::create_dir(&root)?;
    let manifest = create_new_project(&root.join("original"), "Original")?;
    let mut session = StudioSession::new(
        packages::catalog()?.open(manifest)?,
        root.clone(),
        root.join("assets"),
        AssetRegistry::new(),
    )?;
    let result = run(&mut session, &root);
    drop(session);
    fs::remove_dir_all(root)?;
    result
}

fn decision(session: &StudioSession, choice: SwitchChoice) -> UiCommand {
    session.session.command(ResolveSceneSwitch {
        revision: session.revision,
        choice,
    })
}

#[test]
fn accepted_switch_invalidates_same_batch_and_late_picker_commands() -> Result<()> {
    with_project("queued", |session, root| {
        let old = session.session;
        let target = root.join("next");
        let queued = old.remove_asset_reference("shared-name".into());
        let delayed_picker = || old.add_asset_reference(root.join("model.glb"), true);
        let ProjectAction::Switch(scene) =
            session.route(old.create_scene_project(target, "Next".into()))?
        else {
            panic!("clean scene should switch immediately");
        };
        assert_eq!(scene.label(), "Next");
        // Still in the same drain, before exchanging runtimes.
        assert!(matches!(session.route(queued)?, ProjectAction::Handled));
        session.active_scene = *scene;
        for stale in [
            delayed_picker(),
            old.save_scene_manifest(),
            old.load_scene_folder(root.join("original")),
            old.create_scene_project(root.join("forbidden"), "Forbidden".into()),
        ] {
            assert!(matches!(session.route(stale)?, ProjectAction::Handled));
        }
        assert!(!root.join("forbidden").exists());
        assert!(matches!(
            session.route(session.session.remove_asset_reference("shared-name".into()))?,
            ProjectAction::Unlink(_)
        ));
        Ok(())
    })
}

#[test]
fn cancel_keeps_edits_and_previous_prompt_cannot_discard_a_later_switch() -> Result<()> {
    with_project("cancel", |session, root| {
        let id = session.session;
        let target = root.join("new");
        let new_project = || id.create_scene_project(target.clone(), "New".into());
        let original = session.active_scene.manifest_path().to_owned();
        let disk = fs::read(&original)?;
        session.route(id.add_asset_search_root(root.join("models")))?;
        session.route(new_project())?;
        assert!(session.pending_switch.is_some());
        assert!(!target.exists());
        let delayed_discard = decision(session, SwitchChoice::Discard);
        session.route(decision(session, SwitchChoice::Cancel))?;
        assert!(session.pending_switch.is_none() && session.manifest_dirty);
        session.route(new_project())?;
        session.revision += 1; // a newer prompt has been published
        session.route(delayed_discard)?;
        assert!(session.pending_switch.is_some());
        assert!(!target.exists());
        assert!(matches!(
            session.route(decision(session, SwitchChoice::Discard))?,
            ProjectAction::Switch(_)
        ));
        assert!(target.join("scene.json").is_file());
        assert_eq!(fs::read(original)?, disk);
        // Discard commits only on a successful runtime exchange, preserving rollback.
        assert!(session.manifest_dirty);
        Ok(())
    })
}

#[test]
fn save_failure_blocks_reload_and_retry_reads_the_newly_saved_manifest() -> Result<()> {
    with_project("save", |session, root| {
        let id = session.session;
        let manifest = session.active_scene.manifest_path().to_owned();
        session.route(id.add_asset_search_root(root.join("textures")))?;
        session.route(id.load_scene_folder(manifest.clone()))?;
        let backup = manifest.with_extension("backup");
        fs::rename(&manifest, backup)?;
        fs::create_dir(&manifest)?; // force a write failure without changing permissions
        assert!(
            session
                .route(decision(session, SwitchChoice::Save))
                .is_err()
        );
        assert!(session.manifest_dirty && session.pending_switch.is_some());
        assert_eq!(session.session, id);
        fs::remove_dir(&manifest)?;
        let ProjectAction::Switch(reloaded) =
            session.route(decision(session, SwitchChoice::Save))?
        else {
            panic!("retry should save and reopen the original manifest");
        };
        assert!(!session.manifest_dirty);
        assert_ne!(session.session, id);
        assert_eq!(reloaded.asset_roots(), session.active_scene.asset_roots());
        assert_eq!(reloaded.asset_roots().len(), 2);
        Ok(())
    })
}
