function Get-FreelyQualityMetric {
    param($Value, [switch]$Optional)

    if ($Optional -and $null -eq $Value) { return $null }
    if ($Value -isnot [int] -and $Value -isnot [long] -and
        (!$Optional -or ($Value -isnot [double] -and $Value -isnot [decimal]))) {
        throw 'The native quality report contained an invalid metric.'
    }
    if (![double]::IsFinite([double]$Value) -or $Value -lt 0) {
        throw 'The native quality report contained an invalid metric.'
    }
    $Value
}

function Get-FreelyQualityAggregate {
    param($Report, $Receipt, $Profiles, [int]$Machine)

    $modelRevisions = @($Receipt.models | ForEach-Object { ,@($_.id, $_.revision) })
    $reportedModels = $Report.modelRevisions
    $scope = 'native Windows installed ONNX fixed-window quality diagnostic'
    if ($Report.scope -cne $scope -or $Report.wordProfile -cne 'ami' -or
        $Report.variantOrder -isnot [array] -or ($Report.variantOrder -join ',') -cne 'padded,cropActualMel' -or
        (Get-FreelyQualityMetric $Report.seconds) -ne 5 -or (Get-FreelyQualityMetric $Report.nativeMachine) -ne $Machine -or
        $Report.executableSha256 -cne $Receipt.executableSha256 -or
        $Report.onnxRuntimeSha256 -cne $Receipt.onnxRuntimeSha256 -or
        $Report.fixturePlanSha256 -cne $Receipt.fixturePlanSha256 -or
        $reportedModels -isnot [array] -or $reportedModels.Count -ne $modelRevisions.Count) {
        throw 'The native quality report did not bind the exact package, model, and fixture.'
    }
    for ($index = 0; $index -lt $modelRevisions.Count; $index++) {
        $model = $reportedModels[$index]
        if ($model -isnot [array] -or $model.Count -ne 2 -or
            $model[0] -cne $modelRevisions[$index][0] -or $model[1] -cne $modelRevisions[$index][1]) {
            throw 'The native quality report did not bind the exact model revisions.'
        }
    }
    if ($Report.complete -isnot [bool] -or $Report.deadlineReached -isnot [bool]) {
        throw 'The native quality report contained an invalid completion state.'
    }
    $aggregate = [ordered]@{
        scope = $scope; wordProfile = 'ami'; seconds = 5; nativeMachine = $Machine
        executableSha256 = $Receipt.executableSha256
        onnxRuntimeSha256 = $Receipt.onnxRuntimeSha256
        fixturePlanSha256 = $Receipt.fixturePlanSha256
        modelRevisions = $modelRevisions
        variantOrder = @('padded', 'cropActualMel')
        elapsedMilliseconds = Get-FreelyQualityMetric $Report.elapsedMilliseconds
        complete = $Report.complete
        deadlineReached = $Report.deadlineReached
    }
    foreach ($mode in @('paddedWorker', 'cropActualMelWorker')) {
        $lifecycle = [ordered]@{}
        foreach ($field in @('attempted', 'warmed', 'workerHandlePinned', 'workerExitVerified')) {
            $value = $Report[$mode][$field]
            if ($value -isnot [bool] -or ($Report.complete -and !$value)) {
                throw 'The native quality report contained an invalid worker receipt.'
            }
            $lifecycle[$field] = $value
        }
        $aggregate[$mode] = $lifecycle
    }

    $profilesBySource = @{
        localUser = @($Profiles['localUser-5s'])
        systemAudio = @($Profiles['systemAudio-5s'])
        allSources = @($Profiles['localUser-5s'], $Profiles['systemAudio-5s'])
    }
    foreach ($source in @('localUser', 'systemAudio', 'allSources')) {
        $sourceReport = $Report[$source]
        $summary = [ordered]@{}
        foreach ($field in @('plannedWindows', 'comparableWindows', 'referenceWords', 'emptyReferenceWindows',
            'differentExactTranscripts', 'differentNormalizedTranscripts', 'differentTokenCounts',
            'differentExactTranscriptsSameTokenCount')) {
            $summary[$field] = Get-FreelyQualityMetric $sourceReport[$field]
        }
        $sourceProfiles = $profilesBySource[$source]
        if ($summary.plannedWindows -ne ($sourceProfiles.windows | Measure-Object -Sum).Sum -or
            $summary.referenceWords -ne ($sourceProfiles.referenceWords | Measure-Object -Sum).Sum -or
            $summary.emptyReferenceWindows -ne ($sourceProfiles.emptyReferenceWindows | Measure-Object -Sum).Sum -or
            $summary.comparableWindows -gt $summary.plannedWindows -or
            ($Report.complete -and $summary.comparableWindows -ne $summary.plannedWindows)) {
            throw 'The native quality report did not preserve the frozen window and reference counts.'
        }
        foreach ($mode in @('padded', 'cropActualMel')) {
            $scores = [ordered]@{}
            foreach ($field in @('completedWindows', 'failedOrUnattemptedWindows', 'emptySuccessfulWindows',
                'wordErrors', 'wordsOnEmptyReference')) {
                $scores[$field] = Get-FreelyQualityMetric $sourceReport[$mode][$field]
            }
            foreach ($field in @('wer', 'workerProcessingMsP50', 'workerProcessingMsP95')) {
                $scores[$field] = Get-FreelyQualityMetric $sourceReport[$mode][$field] -Optional
            }
            if ($scores.completedWindows + $scores.failedOrUnattemptedWindows -ne $summary.plannedWindows -or
                $scores.emptySuccessfulWindows -gt $scores.completedWindows -or
                ($Report.complete -and $scores.failedOrUnattemptedWindows -ne 0)) {
                throw 'The native quality report did not account for each planned window.'
            }
            $summary[$mode] = $scores
        }
        $aggregate[$source] = $summary
    }
    if ($aggregate.complete -and $aggregate.deadlineReached) {
        throw 'The native quality report both completed and hit its deadline.'
    }
    $aggregate
}
