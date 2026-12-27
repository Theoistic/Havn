//! Havn cleaning up by itself once a disk is nearly full, and how many of the
//! images it built are kept.

use havn_ui_contract::data::nodes::Cleaning;

use super::*;

const REDIS: &str = "docker.io/library/redis:7";

/// An installation whose host's disk the test can fill.
fn on_a_disk(test: &str) -> (Harness<Sim>, TestHost) {
    let host = TestHost::new();
    let h = Sim::start_on(&fresh_dir(test), Host::new(host.clone())).harness(Route::Apps);
    (h, host)
}

fn set(h: &mut Harness<Sim>, change: impl FnOnce(&mut Cleaning)) {
    let mut cleaning = h.world.data().nodes.cleaning;
    change(&mut cleaning);
    run(h, Cmd::SetCleaning(cleaning)).unwrap();
}

/// The names of the images the engine has.
fn images(h: &Harness<Sim>) -> Vec<String> {
    let usage = on_runtime(h, async |runtime| runtime.disk_usage().await.unwrap());
    let mut names: Vec<String> = usage.images.into_iter().flat_map(|one| one.tags).collect();
    names.sort();
    names
}

#[test]
fn a_disk_that_is_nearly_full_is_cleaned_up_of_what_is_havns() {
    let (mut h, host) = on_a_disk("clean-itself");
    create(&mut h, "shop");
    deploy(&mut h, "shop", V1);
    // Long enough for Havn to have seen the image while its release was there.
    h.wait(70);
    deploy(&mut h, "shop", V2);
    // Somebody else's container and image, and a container Havn forgot.
    foreign_container(&h, "old-redis", None);
    havn_container(&h, "havn-shop-web-r0-0", "shop-web-r0-0");
    on_runtime(&h, async |runtime| {
        let theirs = ImageRef::parse("theirs:1").unwrap();
        runtime.pull(&theirs, None).await.unwrap();
    });
    h.wait(130);
    assert_eq!(images(&h), [REDIS, V1, V2, "theirs:1"], "there is room");

    host.disk_used(84);
    h.wait(130);
    assert_eq!(images(&h).len(), 4, "84% is not 85%");

    host.disk_used(87);
    h.wait(130);
    assert_eq!(images(&h), [REDIS, V2, "theirs:1"]);
    assert_eq!(
        h.world.runtime_containers(),
        2,
        "the live one and old-redis"
    );
    let lines = history_lines(&h);
    for what in ["unused images", "stopped containers"] {
        let told = lines
            .iter()
            .filter(|line| line.starts_with("The disk was 87% full, so Havn removed "))
            .filter(|line| line.ends_with(&format!(" of {what}.")));
        assert_eq!(told.count(), 1, "{lines:?}");
    }
    assert_eq!(
        leftover_items(&h, Junk::Images),
        ["theirs:1"],
        "a person can still remove it"
    );
    sound(&h);
}

#[test]
fn an_image_of_an_app_that_was_deleted_is_still_havns() {
    let (mut h, host) = on_a_disk("clean-deleted");
    create(&mut h, "shop");
    deploy(&mut h, "shop", V1);
    h.wait(70);
    let delete = apps::Cmd::Delete { app: "shop".into() };
    let engine = &h.world.engine;
    engine.execute(&admin(), Command::Apps(delete)).unwrap();
    host.disk_used(95);
    let mut h = h.world.restart(true).harness(Route::Apps);
    h.wait(130);
    assert!(images(&h).is_empty(), "{:?}", images(&h));
}

#[test]
fn havn_leaves_a_full_disk_alone_when_told_to() {
    let (mut h, host) = on_a_disk("clean-off");
    set(&mut h, |cleaning| cleaning.on = false);
    havn_container(&h, "havn-shop-web-r0-0", "shop-web-r0-0");
    host.disk_used(99);
    let mut h = h.world.restart(true).harness(Route::Admin(AdminTab::Nodes));
    h.wait(130);
    assert_eq!(h.world.runtime_containers(), 1);
    assert!(h.sees("Havn does not clean up by itself."), "{}", h.text());
    h.press("Clean up when a disk gets full").wait(130);
    assert_eq!(h.world.runtime_containers(), 0);
    sound(&h);
}

#[test]
fn numbers_out_of_range_are_refused() {
    let (mut h, _) = on_a_disk("clean-numbers");
    let usual = Cleaning::default();
    let full = Cleaning { from: 100, ..usual };
    let (why, words) = refused(&mut h, Cmd::SetCleaning(full));
    assert_eq!(why, Why::Invalid);
    assert_eq!(
        words,
        "Havn can clean up from 50% to 95% full, not from 100%."
    );
    let none = Cleaning { keep: 0, ..usual };
    assert_eq!(refused(&mut h, Cmd::SetCleaning(none)).0, Why::Invalid);
}

#[test]
fn builds_beyond_those_kept_go_and_with_them_the_way_back() {
    let commits = [
        "1111111111111111111111111111111111111111",
        "2222222222222222222222222222222222222222",
        "3333333333333333333333333333333333333333",
    ];
    let git = FakeGit::at(commits[0]);
    let remote = git.clone();
    let mut h = Sim::start_with(&fresh_dir("clean-builds"), |config| {
        config.git = Some(remote);
    })
    .harness(Route::Apps);
    create(&mut h, "shop");
    h.open(Route::App("shop".into(), AppTab::Deploy))
        .press("Change")
        .press("Git repository")
        .type_into("Repository", "https://github.com/acme/shop")
        .press("Deploy when the branch changes")
        .press("Save")
        .wait(1);
    let build = |h: &mut Harness<Sim>, commit: &str| {
        git.moves_to(commit);
        h.open(Route::App("shop".into(), AppTab::Deploy))
            .press("Deploy now")
            .wait(75);
    };
    for commit in commits {
        build(&mut h, commit);
    }
    let release = |h: &Harness<Sim>, version: u32| {
        let data = h.world.data();
        data.app("shop").unwrap().release(version).unwrap().clone()
    };
    assert!(leftover_items(&h, Junk::Images).is_empty(), "five are kept");

    set(&mut h, |cleaning| cleaning.keep = 2);
    assert_eq!(
        leftover_items(&h, Junk::Images),
        [release(&h, 1).image],
        "offered at once"
    );
    let node = || "local".to_owned();
    let clean_up = || Cmd::CleanUp {
        node: node(),
        kind: Junk::Images,
    };
    let back = |h: &Harness<Sim>, to| {
        let app = "shop".to_owned();
        let command = Command::Apps(apps::Cmd::Rollback { app, to });
        h.world.engine.execute(&admin(), command)
    };

    // A person starts something from it just before it goes, so it stays.
    let first = ImageRef::parse(&release(&h, 1).image).unwrap();
    let theirs = on_runtime(&h, async |runtime| {
        let spec = ContainerSpec::new("a-look-inside", first);
        runtime.create(&spec).await.unwrap()
    });
    run(&mut h, clean_up()).unwrap();
    assert!(release(&h, 1).image_removed);
    h.wait(1);
    assert!(!release(&h, 1).image_removed, "it is still there");
    let image = release(&h, 1).image;
    let kept = format!("removed 0 B of unused images. Kept: {image} (in use again).");
    let lines = history_lines(&h);
    assert!(lines.iter().any(|line| line.ends_with(&kept)), "{lines:?}");
    on_runtime(&h, async |runtime| {
        runtime.remove(&theirs, true).await.unwrap();
    });
    h.wait(61);

    run(&mut h, clean_up()).unwrap();
    h.wait(1);
    assert_eq!(images(&h), [release(&h, 2).image, release(&h, 3).image]);
    let refusal = back(&h, 1).unwrap_err();
    assert_eq!(refusal.why, Why::Refused);
    assert!(refusal.message.contains("was removed to make room"));
    h.open(Route::App("shop".into(), AppTab::Overview));
    sound(&h);

    // The one that was kept still leads back.
    back(&h, 2).unwrap();
    h.wait(12);
    assert_eq!(h.world.data().app("shop").unwrap().live, Some(4));
}

#[test]
fn an_image_a_rollback_needs_since_it_was_offered_stays() {
    let mut h = shop_live("clean-rollback");
    deploy(&mut h, "shop", V2);
    h.wait(75);
    assert_eq!(leftover_items(&h, Junk::Images), [V1]);
    let app = "shop".to_owned();
    let back = Command::Apps(apps::Cmd::Rollback { app, to: 1 });
    h.world.engine.execute(&admin(), back).unwrap();
    let clean_up = Cmd::CleanUp {
        node: "local".into(),
        kind: Junk::Images,
    };
    assert_eq!(refused(&mut h, clean_up).0, Why::Conflict);
    h.wait(12);
    assert_eq!(h.world.data().app("shop").unwrap().live, Some(3));
}
