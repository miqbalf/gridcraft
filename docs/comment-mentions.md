# Comment @mentions (MN1)

In a threaded comment or a reply, `@` names a Nextcloud account or an e-mail address. The page
that hosts GridCraft (craft_office) finds people, notifies them and shares the file; GridCraft
keeps who was mentioned with the comment and in the file. Contract: craft_office
`docs/superpowers/specs/2026-12-16-comment-mentions-design.md` (branch `feat/mentions`).

## Model

`Comment` (crates/model) has, per entry (0 = the thread, i + 1 = reply i):

- `ids`: a GUID-shaped id, `{8-4-4-4-12}`. An entry gets one when it first mentions someone: it
  is the `commentId` sent with the mention, and `c:<id>` is the anchor of the mail's link. It is
  kept after the mention is edited away, so links already mailed still resolve.
- `mentions`: `{kind: "user" | "email", id, label}`. The text shows `@label`; the list says who
  was meant. A mention whose `@label` is no longer in the text is dropped when the entry is
  written (`mentions_in`).

Commands: `review.newComment` and `review.replyComment` take `mentions` and an optional `id`
and answer `{cell, id}`. The window gives a mentioning entry its id before it runs the command,
so a live step that runs later is known by it.

## File format (.xlsx)

Threaded comments with native mentions ([MS-XLSX] `CT_ThreadedComment` / `CT_Mention`):

```xml
<threadedComment ref="B2" personId="{author}" id="{entry id}">
  <text>Größe @Ann Lee, please check</text>
  <mentions>
    <mention mentionpersonId="{person}" mentionId="{guid}" startIndex="6" length="8"/>
  </mentions>
</threadedComment>
```

- `xl/persons/person.xml` gets one `<person>` per mentioned person: `displayName` = the label,
  `userId` = `nc:<uid>` for a Nextcloud user or `mailto:<address>` for an e-mail address,
  `providerId="None"`. Authors stay as before (`userId` = their name).
- `startIndex` and `length` count UTF-16 units, as the format's text offsets do.
- The entry's `id` is written back as it is, so the comment keeps its id (and the link its
  target) across saves.
- The legacy note (`xl/commentsN.xml`), which LibreOffice and older apps read, carries the same
  text, so they show `@label`.
- Reading: a mention whose person has another kind of `userId` (another office app's directory)
  stays text only. "Remove personal information on save" writes no mentions; the text keeps
  the names.

The native JSON workbook (`.json`) keeps `ids` and `mentions` with the rest of the model.

## Live rooms

The comments of a sheet travel whole in `sheet/<id>/comments`, so a peer that does not know
`ids` and `mentions` would write them away. `LIVE_REVISION` is 4 since MN1: the room schema is
`gridcraft/1_r4_<build>`, and web, live worker and desktop must ship together with a new
`GRIDCRAFT_LIVE_BUILD` (not `g1steps3`, a revision 3 build).

## Host bridge (web, `?host=parent`)

`gridcraft:host` `mentions: true` turns the picker on; `focusComment: "c:<id>"` selects the
comment's cell and shows it in the Comments pane. The app sends `gridcraft:mention-search
{id, q}` (debounced, 250 ms), `gridcraft:mention-send {id, commentId, mentions, excerpt,
anchor}` once per (comment, person) after the comment is committed (alone: when it is added;
live: once the room confirmed the step), and `gridcraft:mention-share` after **Share and
mention**. Answers: `mention-search-result`, `mention-send-result` (`needShare` becomes the
"<name> can't open this file" prompt in the Comments pane), `mention-share-result`, and the
`-failed` forms. Request ids are `s-<n>` (searches) and `m-<n>`.

Every code the page answers becomes a plain sentence naming the person by label, never a raw code
or the uid or address (`crates/ui-egui/src/mentions.rs`: `error_text`, `skip_text`, `share_text`).
A `mail_failed` for a user who is also in `sent` was notified: the window says the email could not
be sent, not that the mention failed. `self`, `invalid` and `already_sent` are not told.

## Desktop (live session)

A file the udinCraft launcher opens live (`--live-session`) has mentions too, for that workbook
only (`apps/gridcraft/src/mention_net.rs`). There is no page: the window calls craft_office's
assist routes itself, `GET /index.php/apps/craft_office/assist/v1/mentions/search?fileId=&q=` and
`POST …/mentions/notify` and `…/mentions/share`, with the bodies, caps and 20 s timeout of the
page's bridge, the session's `fileId`, and the launcher's assist token in `X-Craft-Assist-Token`.
The token is the session file's `assist` (`token`, `expiresAt`), which the launcher renews with
the ticket; the window reads the file again every 2 s. Mentions are on only while it holds a
usable token for an https server (http only on this computer); a 401 retires the token until the
launcher writes a new one. Answers and HTTP statuses become the page's messages and error codes
(`crates/ui-egui/src/mentions/wire.rs`), so the window reads them alike. Each request runs on a
thread of its own; no redirect is followed; the token is never logged. Other workbooks open in
the same window, and a window without a live session, have no picker.

## Not done here

- Notes (the legacy kind) take no mentions; only threaded comments do.
- GridCraft has no Indonesian interface yet; the new strings are English keys for the
  translation catalogs.
