- **Library**: `felis-client-core`'s `Relay::open` returns a `notifications` stream only once the daemon has subscribed
  it, so an event caused right after the open is no longer lost. A `session` filter that matches nothing fails the open
  `no_match` instead of ending the stream `invalid_request`.
