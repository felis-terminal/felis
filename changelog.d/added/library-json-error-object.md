- **Library**: `felis-client-core`'s `json::ErrorObject` converts from `ConnectError` and `SpawnConnectError`, so an
  embedder answers its client for a failed `Relay::connect` as the relay does for a stream's own dial.
