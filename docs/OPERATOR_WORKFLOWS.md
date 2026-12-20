# Preparing and running a show in OpenMix 1.2

## Prepare clips without changing the source

1. Add a local file or a playlist. Open **Trim & cues** on the Desktop toolbar and choose the source. For a playlist, select the numbered item you want to change.
2. Click the timeline or enter a source position in milliseconds. **Use playhead** copies the current position. **Jump** seeks the active source. On a routed input this changes what the audience sees or hears.
3. Set **Mark in** and **Mark out**. The first boundary is included and the last is excluded. Set the start and end of each unwanted interval and click **Skip interval**. Adjacent cuts are allowed. Overlapping cuts and cuts that remove the entire known clip are rejected.
4. To find a chapter quickly, enter a name at the cursor and click **Add cue**. A jump into an excluded interval lands at the next playable position.
5. Use **Detect black frames and silence** to inspect proposed changes. Review each suggestion before accepting it. An intentional fade to black or a silent title may be worth keeping.
6. Check the playable duration and click **Apply edits**. Save the studio preset to keep the edit list. Two entries pointing to the same file can have different cuts and cue points.

For a 5.5-second clip, marks at 1,000 and 4,500 ms with a cut from 2,500 to 3,500 ms retain 2.5 seconds. Clearing a playlist entry's mark restores the input-level mark when one is set.

### Export a new file

Choose a new destination with a compatible extension. **Stream copy** avoids re-encoding and aligns cuts to video keyframes. The exact boundaries can move, particularly with long GOPs. **Frame-accurate re-encode** decodes and joins the retained spans and allows audio fade-in and fade-out durations. For audio-only exports choose an audio container such as WAV or FLAC in re-encode mode. The job requires a working encoder for the selected format and sufficient free space. Existing destinations are protected.

## Operate a rundown

Open **Show rundown** and add cues in show order. Start with a marker for a live introduction, a switch to a prepared clip and a return to the presenter. Set a planned duration and choose a manual, elapsed-time or media-completion trigger. Check the next target before going on air.

| Control | Effect |
| --- | --- |
| GO | Execute the armed cue. A switch or overlay action can affect Program immediately. |
| Hold | Keep timing the current segment and suspend automatic advances. If a deadline passes while held, use GO to advance. |
| Skip | Bypass the next cue without changing Program. Restore it to make it eligible again. |
| Set next | Arm a different cue without executing it. |
| Auto-advance | Allow cue triggers to advance the show. Manual cues still require GO. |
| Stop | Disarm the rundown and reset timers. The current Program and live outputs continue. |

With the rundown panel open and text input unfocused, use Ctrl+Enter for GO, Ctrl+H for hold and Ctrl+K for skip. On macOS use Command in place of Ctrl. Pressing and holding the shortcut does not repeat GO.

The show clock includes time spent on hold. A positive variance means the show is behind schedule. Untimed markers do not contribute to that variance. Watch the Desktop panel, the Web Controller rundown view or the Multiview status strip during a show. When a target is missing, repair or skip that cue before continuing.

Saving a preset stores cue definitions. Loading a show or restoring a recovery copy starts with the rundown disarmed. Active timers and pending media jobs are not stored.

## Connect a control surface

Follow the [Companion module setup](../companion/README.md) for local installation. Use the HTTP and TCP addresses of the same OpenMix instance. Verify Program and Preview feedback first, then try a non-live action. For other controllers, see the [v1 API](contracts/api-v1.md).
