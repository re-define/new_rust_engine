use super::super::stats::RenderAccum;
use super::per_frame;

pub(super) fn print_lighting_summary(r: &RenderAccum, n: f64) {
    let [centers, candidates, filtered, stochastic] = r.light_work.map(|v| v as f64);
    if centers > 0. {
        println!(
            "Local light tiles  sampled={:.1}/f candidates={:.2}/center filtered={:.2}% stochastic={:.2}%",
            centers / n,
            candidates / centers,
            100. * filtered / centers,
            100. * stochastic / centers
        );
    }
    if r.specular_reuse[0] > 0 {
        let [fresh, temporal, spatial, reused] = per_frame(r.specular_reuse, n);
        println!(
            "ReSTIR reflection fresh={fresh:.1}/f temporal={temporal:.1} spatial={spatial:.1} reused={reused:.1}"
        );
    }
    if r.mega_work[0] != 0 {
        let [cells, queries, holes, accepted] = per_frame(r.mega_work, n);
        let [blocked, clear, hw, contact] = per_frame(r.mega_traversal, n);
        println!(
            "MegaLights rays   screen_occluded={blocked:.1} screen_clear={clear:.1} hardware={hw:.1} contact={contact:.1}"
        );
        let [guided, visible, hidden, merged] = per_frame(r.mega_guidance, n);
        println!(
            "MegaLights work  {cells:.0} cells, {queries:.0} shadow queries, {holes:.0} holes, {accepted:.0} supported ({:.2}%) per frame",
            100. * accepted / (accepted + holes).max(1.)
        );
        println!(
            "MegaLights guide receivers={guided:.1}/f visible={visible:.1} suppressed={hidden:.1} merged={merged:.1}"
        );
    }
    if r.direct_history[0] > 0 {
        let [fresh, reused, bicubic, recovered] = per_frame(r.direct_history, n);
        println!(
            "Direct history    fresh={fresh:.1}/f reused={reused:.1} bicubic={bicubic:.1} recovered={recovered:.1}"
        );
    }
    if r.gather_history[0] > 0 {
        let [fresh, reused, fast, limited] = per_frame(r.gather_history, n);
        println!(
            "Gather history    fresh={fresh:.1}/f reused={reused:.1} fast={fast:.1} limited={limited:.1}"
        );
    }
    if r.gi_traversal.iter().any(|&v| v > 0) {
        let [
            screen,
            first,
            resume,
            reproject,
            bounce,
            hw_bounce,
            world_screen,
            world_hw,
        ] = per_frame(r.gi_traversal, n);
        println!(
            "GI traversal      screen_hit={screen:.1} hardware={first:.1} resume={resume:.1} reproject={reproject:.1} bounce={bounce:.1} hardware_bounce={hw_bounce:.1} world_screen={world_screen:.1} world_hardware={world_hw:.1}"
        );
    }
    if r.hit_lighting[0] != 0 {
        let [receivers, candidates, overflow, eligible, selected] = per_frame(r.hit_lighting, n);
        println!(
            "GI hit lighting   receivers={receivers:.1}/f candidates={candidates:.1} sampled_tail={overflow:.1} shadowed={eligible:.1} selected={selected:.1}"
        );
    }
    print_world_cache(r, n);
    print_radiance_and_irradiance(r, n);
}

fn print_world_cache(r: &RenderAccum, n: f64) {
    if r.world_cache[15] != 0 || r.world_cache[0] != 0 {
        let [
            lookups,
            hits,
            parents,
            rejected,
            steps,
            contended,
            full,
            no_data,
            new,
            expired,
            live,
            screen,
            surface,
            shaded,
            sky,
            rays,
        ] = per_frame(r.world_cache, n);
        println!(
            "World cache hash  lookups={lookups:.1}/f hits={hits:.1} ({:.2}%) parent={parents:.1} rejected={rejected:.1} reads={:.3}/lookup",
            100. * hits / lookups.max(1.),
            steps / lookups.max(1.)
        );
        println!(
            "World cache pool  live={live:.1}/f new={new:.1} retired={expired:.1} other_key={contended:.1} bucket_full={full:.1} data_full={no_data:.1}"
        );
        println!(
            "Gather per frame  rays={rays:.1} screen={screen:.1} surface={surface:.1} shaded={shaded:.1} radiance={:.1} environment={sky:.1}",
            r.directional[7] as f64 / n
        );
    }
    if r.directional[0] != 0 {
        let [
            marked,
            ready,
            traced,
            new,
            screen,
            world,
            sky,
            gather,
            reflections,
        ] = per_frame(r.directional, n);
        println!(
            "Radiance cache    marked={marked:.1}/f ready_before={ready:.1} updated={traced:.1} cold={new:.1} screen={screen:.1} world={world:.1} sky={sky:.1} gather={gather:.1} reflected={reflections:.1}"
        );
    }
    if r.probe_coverage[1] != 0 {
        let [marked, pixels, gaps] = per_frame(r.probe_coverage, n);
        let [surface, history] = per_frame(r.probe_recovery, n);
        let [duplicates, limited, pairs] = per_frame(r.adaptive_allocation, n);
        println!(
            "Adaptive probes   duplicate={duplicates:.1} budget_culled={limited:.1} dual_tiles={pairs:.1}"
        );
        println!(
            "Probe fallback    surface={surface:.1} history={history:.1} unresolved={:.1} supported={:.3}%",
            gaps - surface - history,
            100. * (1. - (gaps - surface - history) / pixels.max(1.))
        );
        println!(
            "Probe coverage    marked={marked:.1} receivers={pixels:.1} missing={gaps:.1} coverage={:.3}%",
            100. * (1. - gaps / pixels.max(1.))
        );
    }
}

fn print_radiance_and_irradiance(r: &RenderAccum, n: f64) {
    if r.irradiance[0] > 0 {
        let [
            marked,
            ready,
            updated,
            cold,
            screen,
            world,
            sky,
            base,
            detail,
            stalls,
            pages,
            moved,
            invalid,
            pixels,
            missing,
        ] = per_frame(r.irradiance, n);
        println!(
            "Irradiance field  marked={marked:.1} ready_before={ready:.1} updated={updated:.1} cold={cold:.1} screen={screen:.1} world={world:.1} sky={sky:.1}"
        );
        println!(
            "Irradiance pages  base_rays={base:.1} fine_rays={detail:.1} stalls={stalls:.1} live={pages:.1} relocated={moved:.1} invalid={invalid:.1} pixels={pixels:.1} missing={missing:.1}"
        );
    }
    if r.radiance[0] > 0 {
        let [coarse, refined, stalls, pages] = per_frame(r.radiance_pages, n);
        println!(
            "Radiance pages    base_rays={coarse:.1} fine_rays={refined:.1} stalls={stalls:.1} live={pages:.1} total_misses={} peak_misses={} peak_live={}",
            r.radiance_pages[2], r.peak_radiance_pages[0], r.peak_radiance_pages[1]
        );
        let [split, history, far, quarters, moving, active, mixed] =
            per_frame(r.probe_directions, n);
        println!(
            "Probe directions  split={split:.1} history={history:.1} far={far:.1} solid_angle_cells={:.1} moving={moving:.1} bins={active:.1} mixed={mixed:.1}",
            quarters * 0.25
        );
        let [primary, adaptive, reused, offers, stored, reflected] = per_frame(r.radiance, n);
        println!(
            "Radiance per frame  main={primary:.1} edge={adaptive:.1} reused={reused:.1} offers={offers:.1} stored={stored:.1} merged={:.1} discarded={:.1} reflected={reflected:.1} disoccluded={:.1}",
            r.merged as f64 / n,
            offers - stored - r.merged as f64 / n,
            r.disoccluded as f64 / n
        );
    }
}
