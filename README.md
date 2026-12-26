# Harness² Desktop

A native Mac chat app for trying different ways to answer a question. Watch the drafts appear, inspect the instructions behind each one, and compare the final answer with the first draft.

**[Download Harness² for Mac](https://github.com/GilDowPersonal/harness2-desktop/releases/download/v1.0.0/Harness2-1.0.0-universal.dmg)**   ·   [Release notes and checksum](https://github.com/GilDowPersonal/harness2-desktop/releases/tag/v1.0.0)   ·   [Build from source](#build-from-source)

macOS 14 or later · Apple silicon and Intel · Apache 2.0 · Bring your own account

![A live run showing the first draft and two concurrent refinement branches](docs/live-refinement.png)

## Install

1. Open the DMG and drag **Harness²** to **Applications**.
2. Eject the disk image and open **Harness²** from Applications.
3. Open **Settings** with **⌘,** and connect a provider. The menu next to Send switches providers and models.

**First launch.** This community build is ad hoc signed. It has no Developer ID signature or Apple notarization. Gatekeeper may block a downloaded copy. Verify the source and checksum before deciding whether to follow [Apple’s instructions for opening a trusted app](https://support.apple.com/en-us/102445). You can also build it locally.

<details>
<summary>Check the download</summary>

Download both release assets into the same folder. In that folder, run

```sh
shasum -a 256 -c Harness2-1.0.0-universal.dmg.sha256
hdiutil verify Harness2-1.0.0-universal.dmg
```

The checksum detects a changed or incomplete download. It does not establish the publisher’s identity.
</details>

## Try a conversation

Ask **“Plan a 45-minute study session with three timed steps.”** Answer is the default and normally makes one request. Pick **Refine** underneath the answer to try alternatives. Open a node in **Run graph**, then select **Compare drafts** to see the exact differences. Click **Visualize** to turn the answer into a timeline.

| Mode | What you get |
| --- | --- |
| **Answer** | A direct reply with recent chat context. |
| **Refine** | A first draft, general and task-specific alternatives, a synthesis, the selection and a reflection. |
| **Explain** | A step-by-step explanation with examples. |
| **Visualize** | Connected steps and, when the values share a unit, a proportional chart. A plain text response is shown if the model returns an unusable diagram. |

**Changes** shows the selected step and its notes. **Steps** lists intermediate results and timing. Click the mode badge on an earlier reply to revisit its run. **Stop** cancels the current request. Requests already processed by a provider may count toward your usage.

<details>
<summary>See a completed run and its exact edits</summary>

![Completed live study plan with the reflection and Compare drafts action](docs/completed-run.png)

![Side-by-side comparison of the actual drafts. Removed words are red and additions are green.](docs/compare-drafts.png)
</details>

<details>
<summary>See the same answer as a diagram</summary>

![Visualize renders a three-step plan and a bar showing how the 45 minutes are divided](docs/visualize.png)
</details>

### Cost and limits

One ordinary **Refine** round uses **8 model calls**. Two rounds usually use 16, and three use 23. A malformed proposal can cause an extra request. **Parallel** compares independent proposals. **Sequential** carries the previous synthesis into the next round. Up to two calls run concurrently. Use Answer, Explain or Visualize for a single pass.

The graph records work the app actually performed. The model evaluates its own proposals. Differences between drafts do not prove an improvement in accuracy. Check important answers against independent evidence.

## Connect an account

| Setting | What you need |
| --- | --- |
| **Codex** | A current [native Codex CLI](https://developers.openai.com/codex/cli/) signed in with ChatGPT. The app can start the CLI’s browser login and find the native executable in common installations, including the macOS npm package. |
| **ChatGPT** | Select **Continue with ChatGPT** and approve eligible [ChatGPT plan usage](https://developers.openai.com/siwc/token-sharing-open-source). This requires separate consent from Codex. Use **Account** to add or switch registrations and [Manage usage](https://chatgpt.com/settings/usage) for plan controls. |
| **Claude** | Enter your [Claude Developer API key](https://platform.claude.com/docs/en/manage-claude/api-keys) and model ID. Add a workspace ID for an organization-scoped key. [Anthropic limits subscription sign-in](https://code.claude.com/docs/en/legal-and-compliance#authentication-and-credential-use) in third-party apps. |
| **Gemini API** | Enter your [Google AI Studio API key](https://aistudio.google.com/apikey) and model ID. |
| **Gemini OAuth** | Enable the Generative Language API in your Google Cloud project. Create a **Desktop app** client in [Google Auth Platform](https://console.cloud.google.com/auth/clients). Download its JSON, choose **Connect Google**, check the project and approve access in your browser. The project provides the [quota and billing](https://docs.cloud.google.com/docs/quotas/set-quota-project). See the [Gemini OAuth guide](https://aistudio.google.com/docs/oauth). |
| **Custom API** | Enter the versioned base URL, model ID, and bearer key. Choose Chat Completions or Responses. For example, `https://api.openai.com/v1` or a local server at `http://127.0.0.1:1234/v1`. The app appends the request route. HTTP and an empty key are allowed only for loopback. |

To choose another model, click the provider name beside Send. **Refresh available models** requests up to 64 IDs for the selected API connection. If your service has no model list, enter the exact ID under **Model ID override**. Clear it to return to your provider default.

The native app has no account service of its own. Each provider applies its own access rules, retention, billing and rate limits. The Codex path uses isolated, read-only CLI sessions and receives output at the end of each stage. Direct API responses can stream text as it arrives. Structured diagrams and refinement previews update when their stages finish.

## Local data

- Chats, draft text, run details and preferences are saved in `~/Library/Application Support/Harness2 Desktop/chats.json`. The file is readable only by its owner on creation. It is plain JSON. Delete a chat using the **…** menu beside its title.
- API connections and direct sign-in credentials use macOS Keychain. Codex manages its own login. Keep downloaded Google client files private. Signing out of a Google project revokes that grant and can affect other clients using the same project.
- Each request goes to the selected provider with your message and up to eight recent completed turns, subject to a text limit. Refinement also sends its intermediate instructions and results to that provider. **Switching providers within a chat can share earlier messages with the new provider.** Start a new chat to separate them.
- **File → Import Harness² Runs** optionally imports up to 20 completed text runs from `~/.local/share/harness2/runs/personal/`. The app leaves the original files in place. It includes no telemetry, bundled accounts or shared API keys.

## Keyboard shortcuts

| Shortcut | Action |
| --- | --- |
| Return / Shift+Return | Send / insert a line break |
| ⌘N / ⌘F | New chat / search chats |
| ⌘B / ⌘G | Show or hide chats / the run graph |
| ⌘J / ⌘, | Jump to the latest message / open Settings |

## Build from source

Use a Mac with Xcode Command Line Tools and Rust 1.95 or later. The UI, provider integrations, refinement engine and packaging utility are written in Rust. The UI uses AppKit through `objc2`. Only the optional Codex provider needs a separate executable.

```sh
git clone https://github.com/GilDowPersonal/harness2-desktop.git
cd harness2-desktop
export MACOSX_DEPLOYMENT_TARGET=14.0
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
cargo run --locked
```

For a universal DMG, run these commands from the repository root. The packaging utility uses macOS tools to assemble and ad hoc sign the app, verify the image and write a SHA-256 file in `dist/`.

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin
export MACOSX_DEPLOYMENT_TARGET=14.0
export RUSTFLAGS="--remap-path-prefix=$HOME=/build --remap-path-prefix=/private/var/folders=/tmp/build --remap-path-prefix=/var/folders=/tmp/build"
cargo build --locked --release --target aarch64-apple-darwin --target x86_64-apple-darwin
rustc --edition=2024 packaging/package.rs -o target/package
target/package
open "dist/Harness².app"
```

## Origin and license

This is an independent adaptation of the text refinement approach in [Google Research Harness²](https://github.com/google-research/harness2/tree/6868817518876de8fd170c6a8354daca273b6191). The Mac app handles text and keeps the evidence for each run. Google’s full research package provides benchmark runners, evaluators, executable harnesses and cross-task libraries. The desktop app does not run project code or install generated scripts. There is no affiliation with Google, OpenAI or Anthropic.

See [LICENSE](LICENSE), [NOTICE](NOTICE) and [third-party licenses](THIRD_PARTY_NOTICES.txt).
