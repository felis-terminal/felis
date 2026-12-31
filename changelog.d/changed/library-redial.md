- **Library**: `felis-client-core`'s `Reconnector::redial` returns a `Redial`, with a session that ended meanwhile as
  `Redial::SessionGone` instead of the removed `ReconnectError::SessionGone`.
