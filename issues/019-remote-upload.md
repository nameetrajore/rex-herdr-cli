# Upload dragged files to remote servers

status: open
milestone: M4
depends: 013

Dragging a file into a pane pastes its local path. For a remote server, if the pasted text is one or more local paths that exist, upload them with `com.superlogical.terminal.upload_begin` over a `rex.data.bytes.v1` stream; Rex then types the remote paths (SPEC §3.1). Revision 17 (dev) has `upload_begin` too.

Open: the bytes.v1 framing (how the client ends its input, what "ends with ok" looks like) isn't in the docs; try it against an `rh-*` session.
