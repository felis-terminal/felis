- **Wire**: JSON protocol minor 2. A client scrolls by a relative `viewport_step`, an `attach` stream carries the view's
  own `theme`, and `attached` says in `paced` whether the daemon paces the stream. In `felis-client-core::json`,
  `Open::Attach` gains `theme` and `Item::Attached` gains `paced`.
