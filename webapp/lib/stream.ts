const SCREEN_STREAM_SUFFIX = '-screen'

// The client derives its own screen stream id with this suffix before
// registering; the server mints the same id in registerScreen. The suffix is
// an id-format contract only — stream kinds come from the server as data.
export function screenStreamId(streamId: string) {
  return `${streamId}${SCREEN_STREAM_SUFFIX}`
}
