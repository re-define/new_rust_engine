#requires -Version 7.0
# Keep the requested groups independent of the commands that happen to run.
function New-TestPlan {
    param([string]$Suite, [bool]$Dlss, [object[]]$Groups)
    $registry = [Collections.Generic.Dictionary[string,string[]]]::new([StringComparer]::Ordinal)
    foreach ($group in $Groups) {
        if (!$group.tests.Count -or !$registry.TryAdd($group.label, $group.tests)) {
            throw "Empty or duplicate test group '$($group.label)'"
        }
    }
    $labels = @(
        if ($Suite -in 'Contracts','Workspace','All') { 'boundaries','documentation','hygiene' }
        if ($Suite -eq 'Contracts') { 'movement','audio-example','examples' }
        if ($Suite -in 'Workspace','All') { 'headless-tests','native-input','native-audio','workspace' }
        if ($Suite -in 'Gpu','All') { 'optics','gpu' }
        if ($Dlss) { 'dlss' }
    )
    $plan = [Collections.Generic.Dictionary[string,string[]]]::new([StringComparer]::Ordinal)
    foreach ($label in $labels) {
        if ($label -in 'workspace','movement','examples') {
            $plan.Add($label, [string[]]@())
            continue
        }
        if (!$registry.ContainsKey($label)) { throw "Required test group '$label' is missing" }
        $cases = $registry[$label]
        if ($label -eq 'dlss') { $cases = $registry['gpu'] + $cases }
        $plan.Add($label, $cases)
    }
    return $plan
}

function Confirm-TestResult {
    param($Plan, [string]$Label, [string]$Log)
    if (!$Plan.ContainsKey($Label)) { throw "Unexpected or repeated test group '$Label'" }
    # Cargo exits successfully even when no test matches a filter.
    if (!(Select-String -LiteralPath $Log -CaseSensitive -Pattern '^test result: ok\. [1-9][0-9]* passed;' -Quiet)) {
        throw "$Label ran no tests"
    }
    if ($Label -in 'gpu','dlss' -and (Select-String -LiteralPath $Log -Quiet -Pattern '^test result: .*; [1-9][0-9]* (ignored|filtered out);')) {
        throw "$Label skipped device tests"
    }
    foreach ($test in $Plan[$Label]) {
        $pattern = '^test (?:.*::)?' + [regex]::Escape($test) + ' \.\.\. ok$'
        if (!(Select-String -LiteralPath $Log -Pattern $pattern -CaseSensitive -Quiet)) {
            throw "$Label did not run $test"
        }
    }
    [void]$Plan.Remove($Label)
}

function Assert-TestPlanComplete {
    param($Plan)
    if ($Plan.Count) { throw "Missing test groups: $($Plan.Keys -join ', ')" }
}
