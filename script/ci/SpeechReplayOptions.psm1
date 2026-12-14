# Both the artifact download and the installed runner validate this same mode.
function Get-SpeechReplayOptions {
    @{
        ShortDiagnostic = $env:SHORT_DIAGNOSTIC -ceq 'true'
        ShortQuality = $env:SHORT_QUALITY -ceq 'true'
        OrtNoIntraSpinning = $env:ORT_NO_INTRA_SPINNING -ceq 'true'
        OrtCropActualMel = $env:ORT_CROP_ACTUAL_MEL -ceq 'true'
        OrtCropPartialActualMel = $env:ORT_CROP_PARTIAL_ACTUAL_MEL -ceq 'true'
        OrtCropPair = $env:ORT_CROP_PAIR -ceq 'true'
    }
}

function Assert-SpeechReplayOptions {
    param(
        [switch]$ShortDiagnostic,
        [switch]$ShortQuality,
        [switch]$OrtNoIntraSpinning,
        [switch]$OrtCropActualMel,
        [switch]$OrtCropPartialActualMel,
        [switch]$OrtCropPair
    )
    $variants = @($OrtNoIntraSpinning, $OrtCropActualMel, $OrtCropPartialActualMel, $OrtCropPair)
    $selected = @($variants | Where-Object { $_.IsPresent }).Count
    if ($ShortQuality -and ($ShortDiagnostic -or $selected)) {
        throw 'The five-second ONNX quality run requires its own hosted replay mode.'
    }
    if ($selected -and !$ShortDiagnostic) {
        throw 'ONNX performance switches require the short diagnostic.'
    }
    if ($selected -gt 1) {
        throw 'Choose only one spinning, cropping or paired comparison variant.'
    }
}

Export-ModuleMember -Function Get-SpeechReplayOptions, Assert-SpeechReplayOptions
