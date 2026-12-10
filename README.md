# Tellers CLI — AI video editing from your terminal

Describe a video edit in plain English, upload a folder of footage, or render a project to MP4 with the Tellers command-line tool. Use it to cut a social teaser with AI, ingest a shoot from a shell script, or hand an editable timeline and its media to a post-production team.

[Install](#install-tellers-cli) · [Start an editing chat](#edit-a-video-with-a-prompt) · [Upload footage](#batch-upload-video-audio-and-images) · [Export MP4 and OpenTimelineIO](#export-mp4-and-opentimelineio) · [Automate with JSON](#automate-video-workflows-with-json)

## Install Tellers CLI

On macOS or Linux, install with Homebrew and sign in with your Tellers account. The login opens in your browser and saves a session for future commands.

```bash
brew install tellers-ai/tellers/tellers
tellers login
```

Prebuilt binaries are also available for macOS, Linux, and Windows. Extract the archive for your platform and put the executable on your PATH. [GitHub Releases](https://github.com/tellers-ai/tellers-cli/releases/latest)

## Edit a video with a prompt

After signing in, run `tellers` with an editing prompt. The agent streams its response, then leaves you at a `You:` prompt. Type your next edit there to keep working on the same project.

```bash
tellers "Cut a 20-second night-train teaser using stock footage."
```

![Illustrative Tellers CLI session showing browser sign-in, a streamed first cut, and a follow-up that changes the opening shot and trims the outro](docs/assets/cli-chat.gif)

Try a follow-up like “Open on a close-up and trim the outro to two seconds.” Press Ctrl-D when you’re done.

**Save the finished edit as an MP4.** Add `--export-to` to have the agent edit and render the project, then download the video to a local folder.

```bash
tellers --export-to ./renders --export-rendition 1080p \
  "Make a 15-second teaser from stock footage of night trains.
Name the project Station After Dark."
```

![Example Tellers CLI prompt-to-MP4 workflow showing prompt approval and the downloaded video path](docs/assets/prompt-to-mp4.gif)

The CLI shows the full prompt for approval and saves the export as `./renders/Station After Dark.mp4` if the project uses that name. `--export-to` was added after v0.0.5 and is available when you [build from source](#build-from-source).

## Batch upload video, audio, and images

Point Tellers at a file or a folder from your shoot. A dry run scans the media locally and reports file counts and total video and audio durations. Have `ffprobe` (included with FFmpeg) on your PATH to read durations.

```bash
tellers upload footage --dry-run
```

![Tellers CLI dry run analyzing five media files and reporting video and audio durations](docs/assets/media-dry-run.gif)

Upload MP4 and MOV files to a `campaign` folder in Tellers, keeping the subfolder structure under `footage`.

```bash
tellers upload footage --in-app-path campaign --ext mp4 mov
```

Uploads run in parallel. Use `--parallel-uploads` to set the concurrency, or `--show-status-until-done` to keep the command open while Tellers processes the media. Files of 100 MiB or more use multipart uploads.

Use `tellers upload upload footage` on v0.0.5. Existing scripts can keep using that form with newer builds.

**Recreate a folder tree.** Preview the Tellers folder paths first. Drop `--dry-run` when you’re ready to create the folders.

```bash
tellers upload recreate-filesystem footage --in-app-path campaign --dry-run
```

![Tellers CLI previewing a folder tree with separate directories for music, B-roll, and interviews](docs/assets/folder-preview.gif)

## Export MP4 and OpenTimelineIO

Use the project ID for an existing Tellers edit. Export an MP4 for delivery, an OpenTimelineIO (`.otio`) file for timeline interchange, or an `.otioz` bundle that includes the timeline and every referenced media file.

```bash
# Replace this with your Tellers project ID.
PROJECT_ID="your-project-id"

# Render, wait, and download a 1080p MP4.
tellers project export "$PROJECT_ID" --rendition 1080p --output station-after-dark.mp4

# Export the editable timeline with links to the media.
tellers project export-otio "$PROJECT_ID" --output station-after-dark.otio

# Bundle the timeline and its media for a post-production handoff.
tellers project export-otio "$PROJECT_ID" --output station-after-dark.otioz
```

`project export --output` was added after v0.0.5. On v0.0.5, run `tellers project export "$PROJECT_ID" --wait` and download the resulting asset ID with `tellers asset download`.

To find media IDs in a Tellers folder and download a specific asset, run these commands.

```bash
tellers asset list campaign/b-roll
tellers asset download "your-asset-id" --quality original --output train-arrival.mp4
```

## Automate video workflows with JSON

Run a single agent turn and write its structured result to disk. The JSON includes the chat ID, status, message, and any project or asset references returned for the turn.

```bash
tellers --background --json-response \
  "Make a 15-second teaser from the clips in campaign/b-roll." > result.json
```

In CI, pass `TELLERS_API_KEY` through your secret store. For an unattended MP4 export with `--export-to`, use `--background --no-interaction` to send the prompt immediately and wait for the output.

## Build from source

Install the Rust toolchain and OpenAPI Generator (CI uses 7.17.0), then generate the API client and build the binary.

```bash
git clone https://github.com/tellers-ai/tellers-cli.git
cd tellers-cli
scripts/generate_api.sh
cargo build --release --locked
./target/release/tellers --help
```

For the options supported by your installed version, run `tellers --help` or add `--help` to a subcommand, such as `tellers upload --help`.

[Tellers.ai](https://tellers.ai) · [Changelog](CHANGELOG.md) · [Report an issue](https://github.com/tellers-ai/tellers-cli/issues)
