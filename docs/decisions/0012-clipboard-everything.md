# ADR 0012: How images, formatted text and files in the clipboard are shared

- **Status:** Accepted (2026-12-26). Not yet tried on the real machines.
- **Asked for:** "make everything in clipboard transferrable. files, images, etc." (2026-12-26).
- **Context:** The service shares plain text of up to 1 MB ([ADR 0004](0004-clipboard-text.md)) in datagrams, which do not suit anything large. The helper for files ([ADR 0008](0008-dragging-files.md)) already has a QUIC connection between the devices, and runs in the session of the user, where the clipboard is.

## Decision

1. **One switch, "Share clipboard".** It is the one that the service had for text, and it now stands for everything. The helper runs if the clipboard is shared or files may be dragged, and hears from the service whether it is shared.
2. **The service keeps plain text of up to 1 MB,** the helper sends the rest: HTML, RTF, images as PNG, longer texts and files. So text works as before with an older version at the other end, and while the helper has a problem. If a copy has a text that the service sends, the helper waits half a second longer, so that its richer version is put in last.
3. **What is taken from a copy:** files, if there are any, and nothing else. Otherwise the text in all its forms. An image only if there is no text, because programs add a picture of what is really text or cells.
4. **Small files are fetched at once,** up to 300 MB and 2000 entries, and put in when they are all there. Until then the clipboard of the receiver is empty, so that nobody pastes what was in it before. **Larger ones are fetched when they are pasted.** On Windows the program that pastes reads them while they arrive. On the Mac it waits up to 15 seconds in total, because the system lets nobody wait for longer; if that is not enough, the files are put in once they are there, and have to be pasted again.
5. **Files are kept in "Copied files"** next to Perry's settings, and deleted after a day.
6. **The last copy wins,** by its age, also after a reconnect. If a clipboard is emptied, what came from it is taken out of the other one, too.
7. **Nothing goes round in circles, and nothing stays elsewhere.** What Perry puts in carries a mark, and is never sent back. What a password manager marks as secret is not sent. What is received is kept out of the clipboard history and the cloud clipboard of Windows, and out of Universal Clipboard.
8. **A copy is only listed among the transfers** at the receiver, and only if it takes longer than a second, fails, or lacks files.
9. **Older versions:** the devices tell each other at first what they take. One that says nothing gets dragged files only.

## Left out

- Files that only exist inside a program, such as an attachment in Outlook or a file inside an opened zip on Windows.
- Moving: "cut" arrives as a copy, and the original stays.
- Formats of single programs, such as layers or formulas. They arrive as formatted text or as an image.
