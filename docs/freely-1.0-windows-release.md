# Freely Windows release candidates

For local builds and tests, start with [Windows development](../script/windows/README.md).

Build on a trusted checkout of the candidate revision. Use a native x64 Windows
host for x64 and a native ARM64 Windows host for ARM64. Carry the approved Git
commit and tree, Rust toolchain, Windows SDK version, Visual C++ redistribution
version, and build logs into the release record.

The Windows SDK kit is 10.0.26100.0. For a release build, the [initializer](../script/windows/Initialize-WhisperBuild.ps1)
sets `GPUI_FXC_PATH` to the kit's `fxc.exe`. On ARM64 the pinned kit's x64 FXC
can emit the same architecture-independent shader bytecode. The Windows
package script uses Visual Studio's app-local redistributable CRT files. Use
files covered by your Visual Studio redistribution terms. Keep the exact CRT
version from the verified build environment for that architecture. The package
script downloads and checks pinned WiX and ONNX Runtime archives.
[Microsoft C++ redistribution](https://learn.microsoft.com/en-us/cpp/windows/redistributing-visual-cpp-files?view=msvc-170)

Use native PowerShell with Visual Studio C++ desktop tools and an installed
native LLVM, CMake and Ninja. The Whisper setup uses the registered Visual Studio
installation to load the pinned SDK environment. Both targets use native
`libclang.dll` for bindgen and Ninja for the build. It uses Visual Studio's native
`cl.exe` and the portable instruction baseline on x64. On ARM64 it selects
native `clang-cl.exe` from the same LLVM installation as `libclang.dll`, as
required by the vendored ggml CPU backend. Both C++ compilers enable stack
unwinding for GGUF exception handling.
[Windows ARM C++ support](https://learn.microsoft.com/en-us/windows/arm/add-arm-support)
· [GitHub Windows ARM64 runner inventory](https://github.com/actions/runner-images/blob/main/images/windows/Windows11-VS2026-Arm64-Readme.md)

Keep the environment setup and Cargo commands in the same PowerShell session.
Use a fresh Cargo target directory if the compiler or ISA settings change.
The locked `whisper-rs-sys` can reuse old CMake outputs. The same crate silently
copies bundled Linux bindings if bindgen fails. The release command below
checks the Windows-generated bindings from the current Cargo build event.

## Build and sign each architecture

Configure a code-signing identity with an accessible private key in the trusted
host's CurrentUser\My certificate store. For a machine-store identity, pass
-SigningCertificateStore LocalMachine. Supply the expected certificate
thumbprint and the HTTPS endpoint of a trusted RFC 3161 timestamp authority
through the release environment.
[Windows certificate stores](https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.security/about/about_certificate_provider)
[Microsoft SignTool](https://learn.microsoft.com/en-us/windows/win32/seccrypto/signtool)

Set the endpoint to an approved HTTPS RFC 3161 service. A synthetic SHA-256
request to `https://timestamp.sectigo.com/rfc3161` returned a timestamp whose
token and trust chain verified on the setup host. The release entry point
verifies the actual Authenticode signatures and timestamp trust on Windows.

Set FREELY_RELEASE_ARCHITECTURE to x64 or arm64 and set
FREELY_RELEASE_VC_REDIST_VERSION to the approved version directory name for that
host. Pass the previously reviewed full Git commit and tree hashes from the
release record. Use a clean checkout, Python 3.11 or later and a new absolute
candidate path whose parent already exists. Keep the candidate path outside the
checkout or under an ignored directory.

~~~powershell
$release = @{
    Architecture = $env:FREELY_RELEASE_ARCHITECTURE
    ExpectedRevision = $env:FREELY_RELEASE_EXPECTED_REVISION
    ExpectedSourceTree = $env:FREELY_RELEASE_EXPECTED_SOURCE_TREE
    OutputDirectory = $env:FREELY_RELEASE_OUTPUT_DIRECTORY
    VisualCppRedistVersion = $env:FREELY_RELEASE_VC_REDIST_VERSION
    SigningCertificateThumbprint = $env:FREELY_RELEASE_CERTIFICATE_THUMBPRINT
    TimestampUrl = $env:FREELY_RELEASE_TIMESTAMP_URL
}
./script/windows/Build-SignedRelease.ps1 @release -PreflightOnly
./script/windows/Build-SignedRelease.ps1 @release
~~~

Preflight checks the checkout, native toolchain, signer availability and output
path without compiling or signing. The full run repeats the checks, runs
formatting, Clippy and workspace tests, then uses a fresh Cargo target directory
for the Release executable. It checks the current build's Whisper UCRT bindings,
embedded GPUI shader output and PE architecture before packaging.

The script signs the staged Freely executable and embeds that file in the MSI.
It then signs the MSI. Both signatures use SHA-256 and RFC 3161 timestamps.
The script verifies embedded signatures, trust, the selected certificate and
timestamps before packaging. The entrypoint publishes the completed candidate
directory only after writing and checking the SPDX and provenance receipts.
Its `build` subdirectory holds the transcript, Cargo build events and generated
binding files. If a build fails, the script reports its staging path for
diagnosis. Keep the build logs with the
[signed release set](freely-1.0.0-release.md#build-the-signed-candidate).
Save the printed source tree, provenance SHA-256 and signer thumbprint in the
trusted release record separately from the copied package. Supply those values
to the [installed speech soak](benchmarks.md#windows-onnx-memory-measurement).
Keep the MSI and component inventory SHA-256 values from the accepted
provenance record for the signed install, upgrade and standard-account tests.

## Provision a native x64 QA client on Azure

Use [azure-x64-qa.json](../script/windows/azure-x64-qa.json) to create Windows 11
Enterprise 25H2 single-session on an AMD x86-64 `Standard_D4as_v5` VM with
4 vCPUs and 16 GiB. The template enables Trusted Launch, Secure Boot and vTPM.
It attaches the VM to an existing subnet without a public IP or inbound rules.
Use a subnet in the target region with an existing private RDP route, such as
Azure Bastion or a VPN, and access to Windows activation. The steps below
provide a private route when starting from an empty subscription. The CPU VM
has no dedicated GPU. Confirm Direct3D and the installed panel in the QA session.
[VM size](https://learn.microsoft.com/en-us/azure/virtual-machines/sizes/general-purpose/dasv5-series)
· [Trusted Launch](https://learn.microsoft.com/en-us/azure/virtual-machines/trusted-launch)

Use an authorized Azure subscription with compute quota and permission to
deploy the VM and join the existing subnet. Set the template's `licenseMode` to
`devTest` for an eligible dev/test subscription, including an eligible Student
or Free Trial account. Use `multitenantHostingRights` only when the operator
has the qualifying user entitlement. The template sets `Windows_Client` for
that mode. If Azure rejects the image, quota or license, stop and confirm the
subscription's eligibility before deploying.
[Windows 11 on Azure](https://learn.microsoft.com/en-us/azure/virtual-machines/windows/windows-desktop-multitenant-hosting-deployment)

### Create a private QA network

If you already have a suitable subnet, use its ID and skip this section.
Otherwise choose fresh names for `qa_group`, `qa_vnet`, `qa_subnet` and
`qa_bastion` in the authorized subscription. Use a supported region such as
`westeurope` or `northeurope` for `qa_region`. These commands use example
address ranges. Pick nonoverlapping ranges if joining another private network.
Bastion Developer provides one browser RDP session in the same VNet at no
charge. Connect through the Azure portal with the guest's local Windows
credentials. The VM must accept RDP on port 3389 over the private path.
[Bastion regions and features](https://learn.microsoft.com/en-us/azure/bastion/bastion-sku-comparison)
· [Bastion CLI](https://learn.microsoft.com/en-us/cli/azure/network/bastion#az-network-bastion-create)

In the portal, use the private subnet settings and the Developer SKU tab
to perform the same setup. The one-click default creates a paid Standard
Bastion. [Private subnet settings](https://learn.microsoft.com/en-us/azure/virtual-network/ip-services/default-outbound-access#how-to-configure-private-subnets)
· [Developer quickstart](https://learn.microsoft.com/en-us/azure/bastion/quickstart-host-portal?tabs=developer)

~~~sh
az group create --name "$qa_group" --location "$qa_region" --output none &&
az network vnet create --resource-group "$qa_group" --name "$qa_vnet" \
  --location "$qa_region" --address-prefixes 10.82.0.0/24 --output none &&
qa_subnet_id="$(az network vnet subnet create --resource-group "$qa_group" \
  --vnet-name "$qa_vnet" --name "$qa_subnet" --address-prefixes 10.82.0.0/27 \
  --default-outbound false --query id --output tsv)" &&
az network bastion create --resource-group "$qa_group" --name "$qa_bastion" \
  --vnet-name "$qa_vnet" --location "$qa_region" --sku Developer \
  --query sku.name --output tsv
~~~

Bastion provides the browser session. Windows activation, Windows Update and
downloads from public HTTPS endpoints need explicit outbound connectivity
from the private subnet. Bastion Developer's browser session supports text
copy and paste. Use guest HTTPS to retrieve the candidate and verify its
recorded SHA-256. A private Azure Storage container in the same region can
also stage files without NAT, subject to the storage account's access rules.
Windows activation still needs an outbound route.
[Private subnet outbound rules](https://learn.microsoft.com/en-us/azure/virtual-network/ip-services/default-outbound-access)
· [Bastion file transfer](https://learn.microsoft.com/en-us/azure/bastion/vm-upload-download-native)

If no suitable outbound route exists, add a Standard NAT Gateway and its
Standard IPv4 address after approving the cost. The address belongs to the
gateway. The QA VM keeps its private NIC. As of December 2, 2026 the Azure
USD retail meters are $0.045 per gateway hour, $0.045 per GB processed and
$0.005 per hour for the static IPv4 address in West Europe. Azure rounds a
partial gateway hour up. VM compute, disk and applicable bandwidth charges
are separate. Deallocating the VM leaves the gateway and its IP billing.
[NAT pricing](https://azure.microsoft.com/en-us/pricing/details/azure-nat-gateway/)
· [NAT retail meters](https://prices.azure.com/api/retail/prices?%24filter=productName%20eq%20%27NAT%20Gateway%27%20and%20armRegionName%20eq%20%27Global%27)
· [West Europe IPv4 retail meter](https://prices.azure.com/api/retail/prices?%24filter=armRegionName%20eq%20%27westeurope%27%20and%20meterName%20eq%20%27Standard%20IPv4%20Static%20Public%20IP%27)

Set fresh names for `qa_nat` and `qa_nat_ip` in the QA resource group.

~~~sh
az network public-ip create --resource-group "$qa_group" --name "$qa_nat_ip" \
  --location "$qa_region" --sku Standard --version IPv4 --allocation-method Static --output none &&
az network nat gateway create --resource-group "$qa_group" --name "$qa_nat" \
  --location "$qa_region" --sku Standard --public-ip-addresses "$qa_nat_ip" --output none &&
az network vnet subnet update --resource-group "$qa_group" --vnet-name "$qa_vnet" \
  --name "$qa_subnet" --nat-gateway "$qa_nat" --output none
~~~

### Deploy the QA VM

From the repository root, set `qa_region`, `qa_group`, `qa_subnet_id`,
`qa_vm`, `qa_admin` and `qa_license_mode` for the authorized environment.
Use a fresh Windows computer name of at most 15 characters. List the image
versions available to the subscription and set `qa_image_version` to the
exact version selected.

~~~sh
az vm image list --location "$qa_region" --publisher MicrosoftWindowsDesktop \
  --offer windows-11 --sku win11-25h2-ent --all --output table
az vm image show --location "$qa_region" \
  --urn "MicrosoftWindowsDesktop:windows-11:win11-25h2-ent:$qa_image_version" \
  --query '{architecture:architecture,generation:hyperVGeneration,features:features}'
az vm list-skus --location "$qa_region" --size Standard_D4as_v5 --output table
~~~

Check the image is x64 and Gen2 and supports Trusted Launch. Confirm the VM
size is available in the region. Validate the template before deployment.
Enter the administrator password at Azure CLI's secure parameter prompt.

~~~sh
qa_parameters=(
  "location=$qa_region" "subnetResourceId=$qa_subnet_id"
  "vmName=$qa_vm" "adminUsername=$qa_admin"
  "imageVersion=$qa_image_version" "licenseMode=$qa_license_mode"
)
az deployment group validate --resource-group "$qa_group" \
  --template-file script/windows/azure-x64-qa.json --parameters "${qa_parameters[@]}" &&
az deployment group create --resource-group "$qa_group" --mode Incremental \
  --template-file script/windows/azure-x64-qa.json --parameters "${qa_parameters[@]}"
~~~

~~~sh
az vm show --resource-group "$qa_group" --name "$qa_vm" \
  --query '{image:storageProfile.imageReference,security:securityProfile,license:licenseType}'
~~~

Before the signed test, verify the guest reports Windows 11 25H2 (build
26200), `Win32_OperatingSystem.ProductType = 1` and native x64 PowerShell.
Record the installed image version and adapter. Install the signed candidate
as administrator, then use the [standard-account launch](#launch-from-a-standard-windows-client-account)
and [installed speech soak](benchmarks.md#windows-onnx-memory-measurement)
procedures. This VM covers the client OS and virtual hardware. Physical
peripherals and monitor removal require a separate test.

After the run, deallocate the exact QA VM. Its provisioned disk can still
incur storage charges.

~~~sh
az vm deallocate --resource-group "$qa_group" --name "$qa_vm" &&
az vm get-instance-view --resource-group "$qa_group" --name "$qa_vm" \
  --query 'instanceView.statuses[?starts_with(code, `PowerState/`)].code' --output tsv
~~~

The expected power state is `PowerState/deallocated`.

## Verify the signed candidate

Carry the three candidate files for the architecture into a clean Windows 11
25H2 or newer test environment with working Direct3D. Use native ARM64 and
native x64 clients for the supported architectures. The test environment must
trust the issuer and timestamp authority through Windows. Supply both expected
SHA-256 values and the signer thumbprint from the trusted release record.

~~~powershell
$smoke = @{
    Architecture = $env:FREELY_RELEASE_ARCHITECTURE
    PackageDirectory = 'C:/Freely-candidate'
    ExpectedMsiSha256 = $env:FREELY_RELEASE_MSI_SHA256
    ExpectedComponentInventorySha256 = $env:FREELY_RELEASE_COMPONENT_INVENTORY_SHA256
    ExpectedSigningCertificateThumbprint = $env:FREELY_RELEASE_CERTIFICATE_THUMBPRINT
}
./script/windows/Test-Installed.ps1 @smoke
~~~

The smoke checks the trusted MSI and inventory hashes and the MSI receipt and
signature, installs the package, verifies
the exact installed files and the Freely executable signature, and checks
native rendering, repaint, packaged ONNX Runtime startup and the two display-sharing
recovery shortcuts. It uninstalls its
test copy. Save the install, launch and uninstall logs and the run report with
the release evidence. Use the signed candidate and exact recorded SHA-256 in
the remaining acceptance scenarios.

The smoke report includes `renderer` from the GPUI window that produced the
verified frames. Its fields are `device_name`, `driver_name`, `driver_info`
and `is_software_emulated`. GPUI can report `Unknown Driver`, and `renderer`
is `null` when the window cannot return these details. Save a DXDiag report
from the same QA session to record the available Direct3D feature levels.
The smoke's programmatic repaint and optional `windowReadback` fallback
provide separate evidence from interactive text entry and visible repaint on
the signed client.

### Launch from a standard Windows client account

Install the exact signed candidate on the matching native Windows 11 client
using an administrator account. Sign in interactively with a fresh standard
QA user and open native PowerShell 7. Keep the signed candidate files readable by
that user and use a separate writable evidence directory. Supply the MSI and
component inventory hashes and signer thumbprint from the accepted build record.

~~~powershell
$standardLaunch = @{
    Architecture = $env:FREELY_RELEASE_ARCHITECTURE
    PackageDirectory = 'C:/Freely-candidate'
    ExpectedMsiSha256 = $env:FREELY_RELEASE_MSI_SHA256
    ExpectedComponentInventorySha256 = $env:FREELY_RELEASE_COMPONENT_INVENTORY_SHA256
    ExpectedSigningCertificateThumbprint = $env:FREELY_RELEASE_CERTIFICATE_THUMBPRINT
    EvidenceDirectory = 'C:/Users/FreelyQA/Documents/Freely-evidence'
}
./script/windows/Test-StandardClientLaunch.ps1 @standardLaunch
~~~

The script compares the installed files against the candidate inventory,
verifies both signatures and launches the installed app with no arguments and
only the Windows system directories in its PATH. The exact process and its
native window must be visible, close cleanly and leave the test Job empty.
Keep the JSON receipt with the MSI and the other acceptance files.

### Upgrade from a lower test build

Use a disposable Windows 11 QA machine of the matching architecture with
Freely uninstalled. Sign in with a fresh local administrator account named
`FreelyUpgradeQA` and open elevated, native PowerShell in that account. Record
the machine name and local account SID during provisioning. The check requires
an empty Freely registration and profile. The final explicit cleanup uses the
signed installed executable and runs under this same account.

Build the prior native Release executable from an identified earlier
test revision that writes Desktop settings v1. Package it with
`Package.ps1 -Version 0.9.0` and the signed options above. Retain the source
revision, package SHA-256, embedded executable SHA-256 from the component
inventory, and expected signer thumbprint from the trusted build record.
`-Version` sets the MSI ProductVersion. Use a distinct prior build for this
check.

~~~powershell
$upgrade = @{
    PreviousMsi = "C:/Freely-prior/Freely-0.9.0-windows-$($smoke.Architecture).msi"
    PreviousVersion = '0.9.0'
    PreviousMsiSha256 = $priorMsiSha256
    PreviousExeSha256 = $priorExeSha256
    PreviousSigningCertificateThumbprint = $priorSignerThumbprint
    UpgradeQaComputerName = $expectedQaComputerName
    UpgradeQaAccountSid = $expectedQaAccountSid
}
./script/windows/Test-Installed.ps1 @smoke @upgrade
~~~

When prompted, open the prior installed Freely, choose **Русский** in setup
and close the app.
After upgrade and reinstall, reopen Freely to confirm the Russian setup
heading and **English** button, then close it for explicit cleanup.
The upgrade report and logs are under `install-smoke/upgrade-*`. They record
the MSI registrations, exact file preservation and removal of the v1 settings.
The transcript and legacy settings files are synthetic fixtures. Keep any
separate recording that verifies an actual meeting export with its own evidence.

### Hosted unsigned upgrade

The hosted `162c1bd` run passed the WiX 0.9.0 to 1.0.0 major upgrade on
Windows 11 ARM64 and Windows Server x64. The previous MSI carried a synthetic
native executable. Both jobs verified the candidate's installed executable and
confirmed that the seeded Desktop settings, transcript and legacy file kept
their hashes through upgrade and ordinary uninstall. Each job restored the
empty QA installation and profile before ordinary startup checks.
[ARM64 receipt and logs](https://github.com/4wl2d/Freely/actions/runs/46903478191/artifacts/15616773686) · [x64 receipt and logs](https://github.com/4wl2d/Freely/actions/runs/46903478191/artifacts/15616134490)

### Hosted panel lifecycle smoke

Run this optional check with Freely closed and the candidate installed. The
test host holds the Desktop owner lease and starts a Job-contained panel
through a private, local, same-user pipe. It verifies the panel's first paint
and repaint, requests its retirement, and publishes the report only after
the exact child process exits successfully.

~~~powershell
$exe = Join-Path $env:ProgramFiles 'Freely/freely-desktop.exe'
$report = 'C:/Freely-candidate/hosted-panel-smoke.json'
$process = Start-Process -FilePath $exe -ArgumentList "--hosted-panel-smoke-test `"$report`"" -Wait -PassThru
if ($process.ExitCode -ne 0) { throw "Hosted panel smoke failed ($($process.ExitCode))" }
~~~

Hosted CI runs this command with the installed candidate after the ordinary
launch check and preserves its separate report and logs. Give each manual run a
new report path in an existing directory. Use the installed
smoke and hidden-idle audit for the ordinary application path and its memory
checks.

The hosted supervisor relays the latest complete worker checkpoint while it waits.
On failure, `hosted-watchdog-pre-cleanup.json` records the observed phase before
trying to retire the Job. The final `hosted-watchdog.json` records whether
retirement was verified. Use the visible CI checkpoints if the runner exits
before it can upload either file.

Manually dispatched Rust desktop runs have a concurrency group for the exact
commit. Ordinary PR runs retain their branch or PR concurrency group.

To collect the first setup screen on a disposable GitHub-hosted Windows runner,
add `-CaptureHostedSetup` to the installed test with `-VerifyHostedPanel` and
`-ResidentPanelCheck Startup`. The test reads only the exact visible resident
panel's native client before its first close. A clean Freely profile is
required. The PNG and its SHA-256 receipt are saved in `install-smoke` when
the client readback succeeds. An existing profile, blank readback or timeout
produces a separate outcome receipt, and the ordinary smoke checks proceed.

### Resident Windows launch

Launch Freely from the Start menu or run the installed executable without
arguments. The resident process holds the profile lease, display-sharing
commands and recovery shortcuts. Its authenticated child runs the panel and
owns the ordinary meeting runtime. **Hide Freely for full-display sharing**
retires an idle panel after native concealment and durable work. The regular
launch respects a saved display-sharing lock. Use **End Display Sharing** and
then **Show** to reopen the panel, including after restarting Windows. Closing
a visible panel ends the resident process after its owned work exits.

Verify that hiding during a meeting keeps that meeting alive. End the meeting
and hide again to check that the panel exits and Show starts a new one. If a
process from that panel's Job still runs, the resident owner retains its lease
until the Job is empty. The hidden-idle audit starts the normal installed route
and uses the retired panel's original End and Hide timestamps.

On a disposable Windows profile with an interactive desktop and display sharing
inactive, run the installed test with `-ResidentPanelCheck Startup`. It launches
the installed executable without arguments twice, checks that the owned native
panel is visible, then requests ordinary Close and verifies both processes exit
and the Job is empty in each run.
The Windows CI jobs run this check alongside `-VerifyHostedPanel`.

For idle Hide recovery, use `-ResidentPanelCheck ManualHide` instead. This mode
uses the existing `--resident-panel` command for QA compatibility. When
prompted, with the meeting stopped, select **Hide Freely for full-display
sharing** and confirm **Hide Freely**. The test checks that the original panel
exited with its retirement code, only the same resident process remains in the
test Job, and display-sharing status reports ready with zero visible windows.
It then runs the installed Unlock and Show commands, verifies a different panel
appears under the same owner, and closes it. Both modes save a separate JSON
report via `install-smoke/run.json`.

### Owned Windows meeting service

With Freely closed, launch the installed executable normally. Prepare
Parakeet or an exact bundled multilingual Whisper model, choose the speech
language, and select a meeting application, explicitly choose **All system
audio**, or turn system audio off and keep the microphone enabled. Leave
answers disconnected or verify an exact model on a loopback, named API-key,
custom OpenAI-compatible, Grok Build or approved ChatGPT plan connection.
The separate meeting process receives the committed settings revision and the
Start snapshot of temporary notes and pinned facts. It keeps them in meeting
memory. Missing or changed settings require review before capture begins.

For direct-session comparison on a disposable QA profile, launch Freely with
`FREELY_SEPARATE_LOCAL_SESSION=0` in its environment. Use the ordinary launch
for owned-session acceptance. Earlier QA invocations with the value `1` still
exercise the owned session.

Hosted Windows CI launches the installed EXE without arguments and exercises
Welcome, Start, speech consent, recovery from an unavailable application, and
End. The fixture disables the microphone, supplies no application and uses a
local no-auth speech route. Its receipt binds the native child to the panel,
checks exit codes and the empty Job, and matches Start and End records for the
same PID and session UUID. This is installed lifecycle evidence for an
unavailable source. The hosted End action time includes UI Automation.
Capture, transcription, provider requests and the product End latency gate
require their own verification.

On `e68bb00` the installed fixture passed on Windows 11 ARM64 and Windows
Server x64. Both tests observed the exact owner, panel and meeting child
before End. All three exited with code 0, and both Jobs emptied. The native
trace identifies the same process and session for Start and End. The hosted
End action to child exit took 63 ms on ARM64 and 61 ms on x64.
[Verified receipt summary](../Benchmarks/results/windows-hosted-owned-smoke-e68bb00.json) · [ARM64 artifact](https://github.com/4wl2d/Freely/actions/runs/46918001546/artifacts/15627048542) · [x64 artifact](https://github.com/4wl2d/Freely/actions/runs/46918001546/artifacts/15629685340)

Check that the secure session process starts only after **Start meeting**,
that the panel receives microphone and application text, and that **Pause**,
**Resume** and export work as expected. Use **End** and verify the session
process and its speech worker exit. If the process fails or exceeds the
clean End deadline, the panel disables Start until it confirms the old
session and its Job have emptied. Repeat with the selected application
closed to verify that its source fails independently. The session does not
switch to all-system capture when application capture fails.

With a saved answer model, select **Transcription only** for one meeting.
Repeat with a disconnected plan and an unavailable API key. Verify the
private session opens without reading answer credentials, contacting an
answer service or enabling Hint, Summary, Ask or screen input. Local speech
and transcript export should still work. With cloud speech selected, cancel
the audio approval and confirm the transcription-only choice remains set.
Start again and approve the exact speech route. After capture starts and the
meeting ends, check that the saved answer settings are available again.

On a disposable interactive Windows desktop with an active default render
endpoint, run the explicit application-audio component test from a prepared
native checkout. It plays two synthetic tones, checks capture isolation for
same-name executables in different directories, and verifies that the selected
capture can reopen after its renderer exits while the second capture advances.
An unavailable endpoint or missing audible positive control fails the test.
Use the installed meeting check above for microphone continuity.

```powershell
cmd.exe /d /c "set FREELY_RUN_NATIVE_WASAPI_FIXTURE=1&& cargo test --locked -p freely-desktop --bin freely-desktop -- --ignored --exact windows_app::capture::application_loopback_tests::application_loopback_reopens_exact_path --nocapture"
```

The **Rust desktop** workflow offers the same component test on the public
hosted Windows 11 ARM64 guest. Dispatch the reviewed branch with only
`windows_application_loopback_fixture` enabled. The guest must still obtain a
real render endpoint and capture the two test tones.

Endpoint discovery stopped the `f21a31c` hosted ARM64 test with `0x80070490`
(`Element not found`) before either synthetic renderer started. Capture
isolation and reopen still require a Windows desktop with a working render
endpoint.
[Native job](https://github.com/4wl2d/Freely/actions/runs/47047942422/job/144052314408)

Repeat with only the microphone enabled while an application plays a distinct
test tone. Verify that the session reports only the microphone as active and
the system-audio stream stays stopped through Pause and Resume.

For **All system audio**, the session excludes its authenticated, live parent
panel and the panel's process tree. Verify this on native Windows with distinct
render tones from a process in the panel tree and an independent application.
Disable the microphone for this check. The independent tone should reach the
capture stream, and the panel-tree tone should be absent. In the disposable
test session, repeat with the panel process exiting during activation and during
capture. Confirm that the session publishes no further system PCM after losing
the exclusion root. To test the WASAPI guard independently of the session's
Job cleanup, keep the capture test process alive while its verified parent
exits.

Run the capture and End checks with Parakeet and with the exact Whisper
selection. Include End during Whisper model loading. Record the Whisper model,
speech language and the packaged worker process used for the run.

With a verified loopback model, exercise all four quick actions, a typed
multiline question, Stop, Retry and saving a completed summary. Check that the
child connects only to the verified local endpoint and uses the exact model.
Use distinctive synthetic notes and pinned facts to confirm that the first
answer request includes the Start snapshot and that a fresh meeting without
those fields does not send them.
Record network evidence separately when claiming that the full meeting stayed
offline, since the selected server controls its own activity.

With a verified named API-key or custom answer connection, repeat the text
answer checks and confirm the child uses the selected model and recipient.
The child reads the scoped credential under the settings writer after
verifying the Start revision. The key stays in the child. With a missing or
unreadable named API key, confirm transcription continues and the selected
provider reports a credential error when asked for an answer. After repairing
the key, start a new meeting to use it. Custom connections still check their
credential before capture and send answers only on explicit request.

Run these image checks separately for OpenAI Responses and xAI Responses using
authorized API credentials. Open the saved connection and verify that **Test**
beside **Screen questions** sends only the synthetic test image and prompt to
the displayed provider and exact model.
Changing provider, key or model must require a new image test. A saved test
result alone must never authorize screen capture or upload.

For each verified route in the owned session, approve one frame
with an explicit question. Compare the panel preview with the PNG and recipient
seen by the fixture. Repeat with a different selection, mixed DPI, a resized
source, and a request delayed past the preview deadline. Close the source or
press Stop, Hide, Pause or End during upload and verify that the sender admits
no further HTTP body chunks. Measure already buffered transport data separately.
Check that an answer still arrives if the image was sent before the deadline and
the provider responds later.

After the fixture interrupts an owned visual answer, choose **Try again with a
new picture**, select the source again and approve a fresh preview. Check that the
fixture receives the original question and the freshly reviewed PNG at the
same verified recipient. Supersede a retry while reviewing the new picture and
check that approval for the old generation sends no request. Stop the retried
answer and verify that new image upload chunks stop.

In the owned session with each verified image route, preview a source or
region, open **Automatic screen context** and choose **Turn on for this meeting**.
Before that action, check that the preview stays local and no question can trigger an
automatic frame. After approval, verify that a question unrelated to the screen sends no
image and a screen-related question sends a fresh frame from the approved area.
Stop the exact generation before its capture request arrives and during upload.
Repeat with source close, resize, Hide and End while WGC is active. End should
be confirmed only after the panel capture worker and child Job have ended.

For Grok Build, use a fixture or an explicitly authorized QA subscription
and synthetic meeting content. Confirm the child uses the dedicated Freely
account profile and exact saved first-party model. Grok adds only the
workspace ID to the existing Start snapshot. The child checks the
catalog, rechecks the settings revision and waits for Begin before starting
capture. Test cancellation during that check and removal of the workspace
after both ordinary End and verified forced retirement. An abrupt exit of the
panel can leave private request files for explicit Freely data cleanup.

For ChatGPT Plan, use the authorized QA account or the contract fixture. Start
with the exact approved account and model. Check that the meeting requests a
text-only answer through the authenticated owner and that no bearer or renewal
token crosses the process channel. Hold a request before upload, then repeat
with Stop and with End. The fixture must see no newly admitted prompt bytes
after either action. Capture any transport bytes already admitted before the
action separately. Test Stop followed by a new question and verify that End
still releases the meeting Job while an already started token renewal settles
with the same account outside the Job.

The separate session also supports a verified cloud transcription profile
with any of the answer connections listed above. Review
the cloud audio prompt and explicitly approve the provider, model, region and
sources for that meeting. The host passes the confirmation to the session via
its private channel. The session resolves any required credential from
Windows Credential Manager.

Use a contract fixture or an authorized operator account for cloud validation.
Check Start without approval, a changed selection, and cancellation while
the child is still preparing. For an approved meeting, verify **Stop cloud
audio** closes the sources and provider before the stopped status appears.
Queue Begin or Resume before stopping cloud audio or ending the meeting and
verify the separate revocation signal blocks earlier queued commands. Check that
microphone retry does not reopen the revoked route.

### Sleep, screen lock and session changes

Windows watches the current sign-in session from a message-only window in
the process that owns capture. It starts watching before the separate
meeting process prepares its providers. Start and Resume check that Windows
reports an active, unlocked session. Unlocking or reconnecting leaves audio
paused until the user chooses Resume.
[Windows session notifications](https://learn.microsoft.com/en-us/windows/win32/termserv/wm-wtssession-change) ·
[Windows session state](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/ns-wtsapi32-wtsinfoex_level1_w)

On an interactive Windows 11 client, lock and unlock the screen, switch
users and disconnect and reconnect a Remote Desktop session. Repeat each
check with the panel hidden. Confirm that a pending Start during provider
preparation cannot start capture after the interruption. In an active
meeting, verify capture stops and a Resume queued before the interruption
cannot reopen either source. Repeat with a UI Automation Resume queued
while already paused, then lock and unlock a second time before delivery.
Pause the microphone separately and repeat.
After explicit meeting Resume, only computer audio should return. Repeat
with the source roles reversed.

On a Windows 11 QA machine, record the available sleep states and exercise
sleep and wake during capture with an answer in flight. Run this once with
the direct session and once with the separate session. After wake, verify
that both sources remain paused, old responses and screen approvals do not
return, and Presentation stays closed. Resume explicitly and verify the
same selected sources come back. Repeat with a session still preparing, and
confirm the display-sharing lock stays active if it was already set.
[Windows power notifications](https://learn.microsoft.com/en-us/windows/win32/api/powerbase/nf-powerbase-powerregistersuspendresumenotification) ·
[Modern Standby and S3](https://learn.microsoft.com/en-us/windows-hardware/design/device-experiences/modern-standby-vs-s3)

PR CI uses the unsigned Package.ps1 mode to exercise packaging on hosted
runners. Keep those outputs in the hosted test artifacts. Publish the files
that passed acceptance only after the release has approval and has been merged.
Keep the preceding signed package and receipts for rollback. To roll back,
export or back up any user data needed for the return, uninstall the current
app, verify the older package's SHA-256 and signature, and install the older
package on the matching architecture.

### ARM64 virtual machine

Use the Microsoft Arm64 ISO chooser and retain the edition, language and
published SHA-256 with the QA evidence. The public chooser offered Windows 11
26H2 on 2026-12-01. Its English Arm64 ISO had SHA-256
`8992f2d2cfd2fa647e579e9eb31fc21f34da8333c29b6170fde17d2ed6623e9c`.
Microsoft's generated download links expire after 24 hours. Use the published
hash for the actual download if the release or language differs. A 26H2 guest
covers build 26300. Use Windows 11 build 26200 for the 25H2 minimum-version
check. [Microsoft Arm64 ISO and hashes](https://www.microsoft.com/en-us/software-download/windows11arm64) · [Windows release information](https://learn.microsoft.com/en-us/windows/release-health/windows11-release-information)

On Apple Silicon, create the stopped QA guest from the verified ISO. The
helper uses the UTM 5.0.9 QEMU scripting dictionary. It configures Arm64
hardware virtualization, UEFI and TPM, four vCPUs, 8 GiB RAM, an 80 GiB sparse
QCOW2 NVMe disk, shared NAT and one accelerated display. You can supply the
official UTM Guest Tools ISO as the third argument. Otherwise, use the empty
removable drive to mount it from UTM. [UTM scripting](https://docs.getutm.app/scripting/scripting/) · [UTM Windows guest tools](https://docs.getutm.app/guest-support/windows/)

~~~sh
bash script/windows/create_arm64_utm_guest.sh /absolute/path/to/WindowsArm64.iso \
  8992f2d2cfd2fa647e579e9eb31fc21f34da8333c29b6170fde17d2ed6623e9c \
  /absolute/path/to/utm-guest-tools.iso
~~~

The person setting up the guest completes Windows Setup, including license
acceptance, account setup and any UTM automation prompt. Install the guest
tools and select the experimental DirectX driver for graphics acceptance.
Set the Windows desktop to 1920 × 1080. Record the UTM version, guest build and
architecture, display resolution, adapter, driver and Direct3D feature levels.
Save the DXDiag report alongside the launch and repaint evidence.
[UTM accelerated Windows graphics](https://docs.getutm.app/guest-support/windows/#directx-graphics) · [Microsoft DXDiag](https://support.microsoft.com/en-us/windows/hardware/display-graphics/which-version-of-directx-is-on-your-pc)

Eject the installer media and shut down Windows after setup. Create the clean
disk snapshot before installing Freely. For each test, restore the snapshot
while the guest is stopped, start it, copy in the exact MSI and its receipts,
and shut down Windows after collecting the evidence. [UTM snapshots](https://docs.getutm.app/advanced/snapshots/)

~~~sh
utmctl=/Applications/UTM.app/Contents/MacOS/utmctl
vm='Freely Windows 11 ARM64 QA'
"$utmctl" snapshot create "$vm" --name 'Freely clean Windows'
# For each subsequent test
"$utmctl" snapshot restore "$vm" --snapshot 'Freely clean Windows'
"$utmctl" start "$vm"
~~~

Run the installed Release window through text entry and visible repaint. In the
disposable QA profile, open **Context and instructions** in Settings and choose
**Edit instructions** beside **Instructions for the AI**. Type synthetic English and Russian
text, then resize the Settings window and check that its text redraws correctly.
Save the before and after captures with the signed MSI and installed executable
hashes. If the guest graphics driver cannot render the window, record the
graphics failure and use
the guest for installation, native process and worker IPC, credential storage and the
[headless speech replay](benchmarks.md#windows-onnx-memory-measurement).
Verify rendering, physical-device capture and latency on a Windows 11 client
with working Direct3D. Record x64 emulation on ARM separately from native x64.

### Compact panel position

On native Windows with two monitors at different DPI, drag the compact
meeting panel by its title bar to the secondary monitor. Expand and collapse
the panel, then restart Freely and start another meeting. Verify the saved
position on the secondary monitor. With another app in the foreground,
disconnect that monitor and check the compact panel remains in a visible work
area and focus stays with the other app. Repeat the disconnect during the
full-display lock and confirm Freely stays hidden until explicit Show.

### Settings window

From meeting preparation, open **Settings**. Check that Freely keeps one process
for both windows and that the Settings window has its own title and keyboard
focus. Switch sections with Tab and Enter, repeat with Narrator and 200% text
scaling, change a source or interface setting, then close Settings and verify the
main panel uses the saved value. Repeat while preparing a connection and using
the diagnostics save dialog. Close the main panel while Settings is open and
verify both windows retire. In Settings, choose **Privacy** and confirm full-display
sharing. Verify zero visible owned windows before readiness. Unlock and use
explicit Show to recover only the main panel.

The optional `windows_text_size_discovery` input to Rust desktop runs a
dedicated read-only UI Automation probe on hosted Windows 11 ARM64. It
compiles only the native probe with MSVC and the pinned Windows SDK. Its
`freely-hosted-windows-text-size-discovery-arm64` artifact records metadata for
the English **Text size** slider and **Apply** button from the verified Windows
Settings window. The probe only
closes a window owned by the new Settings process returned by the OS launcher.
An unverified owner or unavailable or ambiguous controls produce a `noOp`
receipt. Compile and runtime errors fail the job. The 200% text-size
acceptance scenario above remains a separate client check.

The receipt separates shell launch success, receipt of a process handle,
and the same-session, new-process and expected-image checks. It includes
fixed outcomes from reading the Settings package registration for the
current user and its `ms-settings` manifest declaration. The declaration
records a prerequisite for direct activation. Process IDs, window handles,
package identity strings and raw manifests are excluded from the receipt.

With discovery enabled, `windows_text_size_packaged_activation` selects a
second read-only launch method. It derives the application identifier from the
registered Settings package and uses Windows packaged application activation
to get a process ID. The probe verifies the process and pins its visible window
before opening the documented Text size URI. It reads and closes only that
same window. Unsupported activation or loss of the exact window produces a
`noOp` receipt.

## Check full-display sharing

Begin **Hide Freely for full-display sharing** during a meeting. From a shell,
run the installed executable with `--display-share-status`. Readiness requires
`active: true`, `ready: true` and `visible_windows: 0`. Repeat during an active
Presentation and verify readiness follows native capture teardown. Capture the
receiver's view separately and confirm the meeting remains active.

After sharing, press Ctrl+Alt+Shift+F8 or choose **Freely End Display Sharing**
in Start. The hidden owner moves to `awaiting_show`. Press Ctrl+Alt+Shift+F9
or choose **Freely Show** to return to the panel. Repeat after terminating and
restarting the owner to verify the saved mode and the two explicit transitions.
