// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026 Konstantin Vyatkin
use crate::int_stream::{EOF, IntStream, UNKNOWN_SOURCE_NAME};
use std::cell::Cell;

pub use crate::token::TokenIter;
use crate::token::{
    DEFAULT_CHANNEL, TOKEN_EOF, Token, TokenId, TokenSink, TokenSource, TokenSourceError,
    TokenSpec, TokenStore, TokenStoreError, TokenView,
};

#[derive(Debug)]
struct BufferedSourceError {
    token_index: usize,
    error: TokenSourceError,
}

#[derive(Debug)]
pub struct CommonTokenStream<S> {
    source: S,
    store: TokenStore,
    source_token_count: usize,
    source_error_count: usize,
    next_visible_after: Vec<usize>,
    cursor: usize,
    channel: i32,
    requested_token_count: Cell<usize>,
    source_errors: Vec<BufferedSourceError>,
}

const UNKNOWN_NEXT_VISIBLE: usize = usize::MAX;

fn hidden_boundary(token: TokenView<'_>) -> bool {
    token.channel() == DEFAULT_CHANNEL || token.token_type() == TOKEN_EOF
}

fn buffer_token_source<S>(
    source: &mut S,
) -> Result<(TokenStore, Vec<BufferedSourceError>), TokenStoreError>
where
    S: TokenSource,
{
    let source_name = source.source_name().to_owned();
    let mut store = TokenStore::new(source.source_text(), source_name);
    let mut source_errors = Vec::new();
    loop {
        let expected_id = store.len();
        let mut sink = TokenSink::new(&mut store);
        let id = source.next_token(&mut sink)?;
        let appended = sink.token_count().saturating_sub(expected_id);
        if appended != 1 || id.index() != expected_id {
            return Err(TokenStoreError::invalid_source_output(
                expected_id,
                id.index(),
                appended,
            ));
        }
        source_errors.extend(
            source
                .drain_errors()
                .into_iter()
                .map(|error| BufferedSourceError {
                    token_index: id.index(),
                    error,
                }),
        );
        let token = sink
            .view(id)
            .expect("token source returned an ID it did not emit");
        if token.token_type() == TOKEN_EOF {
            break;
        }
    }
    Ok((store, source_errors))
}

impl<S> CommonTokenStream<S>
where
    S: TokenSource,
{
    /// Creates and fills a token stream that filters lookahead to the default
    /// channel.
    ///
    /// Use [`Self::try_new`] when token/source limit errors should be handled
    /// instead of reported as a construction panic.
    pub fn new(source: S) -> Self {
        Self::try_new(source).unwrap_or_else(|error| panic!("failed to buffer tokens: {error}"))
    }

    pub fn try_new(source: S) -> Result<Self, TokenStoreError> {
        Self::try_with_channel(source, DEFAULT_CHANNEL)
    }

    /// Creates and fills a token stream whose `LT/LA` operations see only
    /// `channel`.
    pub fn with_channel(source: S, channel: i32) -> Self {
        Self::try_with_channel(source, channel)
            .unwrap_or_else(|error| panic!("failed to buffer tokens: {error}"))
    }

    pub fn try_with_channel(mut source: S, channel: i32) -> Result<Self, TokenStoreError> {
        let (store, source_errors) = buffer_token_source(&mut source)?;
        let source_token_count = store.len();
        let source_error_count = source_errors.len();
        let mut stream = Self {
            source,
            store,
            source_token_count,
            source_error_count,
            next_visible_after: vec![UNKNOWN_NEXT_VISIBLE; source_token_count],
            cursor: 0,
            channel,
            requested_token_count: Cell::new(0),
            source_errors,
        };
        stream.cursor = stream.adjust_seek_index(0);
        stream.requested_token_count.set(0);
        Ok(stream)
    }

    /// Replaces the token source and eagerly buffers it through EOF.
    ///
    /// The configured channel is retained; cursor, token storage, requested
    /// lookahead, and buffered source errors are reset.
    pub fn set_token_source(&mut self, source: S) {
        self.try_set_token_source(source)
            .unwrap_or_else(|error| panic!("failed to buffer tokens: {error}"));
    }

    /// Fallible form of [`Self::set_token_source`].
    pub fn try_set_token_source(&mut self, source: S) -> Result<(), TokenStoreError> {
        let replacement = Self::try_with_channel(source, self.channel)?;
        *self = replacement;
        Ok(())
    }

    /// Rebuffers the current token source after it has been reset or re-fed.
    ///
    /// This supports fully owned recognizer stacks: mutate the nested source
    /// through [`Self::token_source_mut`], then call `refill` without moving the
    /// lexer out of the stream.
    pub fn refill(&mut self) {
        self.try_refill()
            .unwrap_or_else(|error| panic!("failed to buffer tokens: {error}"));
    }

    /// Fallible form of [`Self::refill`].
    pub fn try_refill(&mut self) -> Result<(), TokenStoreError> {
        let (store, source_errors) = buffer_token_source(&mut self.source)?;
        self.store = store;
        self.source_token_count = self.store.len();
        self.source_error_count = source_errors.len();
        self.next_visible_after = vec![UNKNOWN_NEXT_VISIBLE; self.source_token_count];
        self.cursor = self.adjust_seek_index(0);
        self.requested_token_count.set(0);
        self.source_errors = source_errors;
        Ok(())
    }

    /// Idempotent eager-buffering operation. Construction already buffers
    /// through EOF so the store can be shared with CST nodes.
    pub fn fill(&mut self) {
        self.note_requested_count(self.source_token_count);
        self.cursor = self.adjust_seek_index(self.cursor);
    }

    /// Returns a borrowing view of the token at an absolute buffered index.
    pub fn get(&self, index: usize) -> Option<TokenView<'_>> {
        self.get_id(index).and_then(|id| self.store.view(id))
    }

    /// Returns the compact ID at an absolute buffered index.
    pub fn get_id(&self, index: usize) -> Option<TokenId> {
        self.note_requested_count(index.saturating_add(1));
        (index < self.source_token_count)
            .then(|| TokenId::try_from(index).ok())
            .flatten()
    }

    /// Returns the token at one-based lookahead/lookbehind offset, skipping
    /// tokens outside the configured channel for positive offsets.
    pub fn lt(&self, offset: isize) -> Option<TokenView<'_>> {
        self.lt_id(offset).and_then(|id| self.store.view(id))
    }

    /// Returns the compact token ID at one-based lookahead/lookbehind offset.
    pub fn lt_id(&self, offset: isize) -> Option<TokenId> {
        if offset == 0 {
            return None;
        }
        if offset < 0 {
            return offset
                .checked_neg()
                .map(isize::cast_unsigned)
                .and_then(|offset| self.lb_id(offset));
        }

        let mut index = self.next_token_on_channel(self.cursor, self.channel);
        let mut remaining = offset;
        while remaining > 1 {
            index = self.next_token_on_channel(index + 1, self.channel);
            remaining -= 1;
        }
        self.get_id(index)
    }

    pub fn lb(&self, offset: usize) -> Option<TokenView<'_>> {
        self.lb_id(offset).and_then(|id| self.store.view(id))
    }

    fn lb_id(&self, offset: usize) -> Option<TokenId> {
        if offset == 0 || self.cursor == 0 {
            return None;
        }
        let mut index = self.cursor;
        let mut remaining = offset;
        while remaining > 0 {
            index = self.previous_token_on_channel(index, self.channel)?;
            remaining -= 1;
        }
        self.get_id(index)
    }

    pub const fn token_source(&self) -> &S {
        &self.source
    }

    /// Returns the current source for in-place lexer re-feeding.
    pub const fn token_source_mut(&mut self) -> &mut S {
        &mut self.source
    }

    /// Iterates borrowing views of the original buffered token sequence.
    pub fn tokens(&self) -> TokenIter<'_> {
        self.note_requested_count(self.source_token_count);
        self.store.iter_range(0..self.source_token_count)
    }

    /// Borrows the off-default-channel tokens immediately before an absolute
    /// source token index, in source order. Use `.next_back()` for the nearest.
    ///
    /// The run ends at the previous default-channel token or the start of input,
    /// regardless of the stream's lookahead channel. `None` selects the whole
    /// run. `Some(channel)` filters it without crossing a boundary.
    /// `Some(DEFAULT_CHANNEL)` always yields an empty iterator in both directions.
    ///
    /// An EOF index includes trailing trivia. Invalid indices and parser
    /// insertions yield an empty iterator. Neither direction moves the cursor
    /// or requests additional lexer diagnostics.
    pub fn hidden_tokens_to_left(
        &self,
        index: usize,
        channel: Option<i32>,
    ) -> impl DoubleEndedIterator<Item = TokenView<'_>> {
        // Inspect the store directly so even the boundary probe is invisible
        // to the stream's requested-token accounting.
        let end = if index < self.source_token_count {
            index
        } else {
            // An invalid anchor has no neighbors. Scan the empty prefix.
            0
        };
        let start = self
            .store
            .iter_range(0..end)
            .rposition(hidden_boundary)
            .map_or(0, |previous| previous + 1);
        self.store
            .iter_range(start..end)
            .filter(move |token| channel.is_none_or(|selected| token.channel() == selected))
    }

    /// Like [`Self::hidden_tokens_to_left`], but borrows the run immediately
    /// after `index`, stopping before the next default-channel token or EOF.
    /// Results are in source order, with the nearest matching token first.
    pub fn hidden_tokens_to_right(
        &self,
        index: usize,
        channel: Option<i32>,
    ) -> impl DoubleEndedIterator<Item = TokenView<'_>> {
        let start = index.saturating_add(1).min(self.source_token_count);
        let end = self
            .store
            .iter_range(start..self.source_token_count)
            .position(hidden_boundary)
            .map_or(self.source_token_count, |offset| start + offset);
        self.store
            .iter_range(start..end)
            .filter(move |token| channel.is_none_or(|selected| token.channel() == selected))
    }

    pub const fn token_count(&self) -> usize {
        self.source_token_count
    }

    /// Returns the total number of diagnostics emitted while buffering the
    /// current token source, including diagnostics already delivered through
    /// [`Self::drain_source_errors`].
    pub const fn number_of_source_errors(&self) -> usize {
        self.source_error_count
    }

    /// Returns the canonical token store owned by this stream.
    #[must_use]
    pub const fn token_store(&self) -> &TokenStore {
        &self.store
    }

    /// Consumes the stream and returns its canonical token store.
    #[must_use]
    pub fn into_token_store(self) -> TokenStore {
        self.store
    }

    pub(crate) fn token_view(&self, id: TokenId) -> Option<TokenView<'_>> {
        self.store.view(id)
    }

    pub(crate) fn insert(&mut self, spec: TokenSpec) -> Result<TokenId, TokenStoreError> {
        self.store.push(spec)
    }

    fn note_requested_count(&self, count: usize) {
        self.requested_token_count.set(
            self.requested_token_count
                .get()
                .max(count.min(self.source_token_count)),
        );
    }

    /// Moves a raw token index to the next token visible on this stream's
    /// channel.
    fn adjust_seek_index(&self, index: usize) -> usize {
        self.next_token_on_channel(index, self.channel)
    }

    /// Finds the next buffered token on `channel`.
    fn next_token_on_channel(&self, mut index: usize, channel: i32) -> usize {
        while let Some(id) = self.get_id(index) {
            if self.store.token_type(id) == Some(TOKEN_EOF)
                || self.store.channel(id) == Some(channel)
            {
                return index;
            }
            index += 1;
        }
        index
    }

    /// Finds the previous buffered token on `channel`.
    fn previous_token_on_channel(&self, mut index: usize, channel: i32) -> Option<usize> {
        while index > 0 {
            index -= 1;
            let id = self.get_id(index)?;
            if self.store.token_type(id) == Some(TOKEN_EOF)
                || self.store.channel(id) == Some(channel)
            {
                return Some(index);
            }
        }
        None
    }

    /// Finds the previous buffered token visible to this stream before
    /// `index`.
    pub fn previous_visible_token_index(&self, index: usize) -> Option<usize> {
        self.previous_token_on_channel(index, self.channel)
    }
}

impl<S> IntStream for CommonTokenStream<S>
where
    S: TokenSource,
{
    fn consume(&mut self) {
        if self.la(1) == EOF {
            return;
        }
        let current = self.next_token_on_channel(self.cursor, self.channel);
        self.cursor = self.adjust_seek_index(current + 1);
    }

    fn la(&mut self, offset: isize) -> i32 {
        self.la_token(offset)
    }

    fn index(&self) -> usize {
        self.cursor
    }

    fn seek(&mut self, index: usize) {
        self.cursor = self.adjust_seek_index(index);
    }

    fn size(&self) -> usize {
        self.source_token_count
    }

    fn source_name(&self) -> &str {
        let source_name = self.source.source_name();
        if source_name.is_empty() {
            UNKNOWN_SOURCE_NAME
        } else {
            source_name
        }
    }
}

impl<S> CommonTokenStream<S>
where
    S: TokenSource,
{
    pub fn la_token(&self, offset: isize) -> i32 {
        self.lt_id(offset)
            .and_then(|id| self.store.token_type(id))
            .unwrap_or(TOKEN_EOF)
    }

    /// Returns the token type at a buffered absolute index. Past-EOF reads are
    /// reported as `TOKEN_EOF`.
    pub fn token_type_at_index(&self, index: usize) -> i32 {
        self.get_id(index)
            .and_then(|id| self.store.token_type(id))
            .unwrap_or(TOKEN_EOF)
    }

    /// Returns the token channel visible to `LT/LA` operations.
    pub const fn channel(&self) -> i32 {
        self.channel
    }

    /// Returns the next parser-visible token index after consuming the token
    /// at `index`, skipping hidden-channel tokens.
    pub fn next_visible_after(&mut self, index: usize) -> usize {
        if let Some(cached) = self
            .next_visible_after
            .get(index)
            .copied()
            .filter(|cached| *cached != UNKNOWN_NEXT_VISIBLE)
        {
            return cached;
        }

        let mut next = index + 1;
        let found = loop {
            match self.get_id(next) {
                Some(id)
                    if self.store.token_type(id) != Some(TOKEN_EOF)
                        && self.store.channel(id) != Some(self.channel) =>
                {
                    next += 1;
                    continue;
                }
                _ => break next,
            }
        };
        if let Some(slot) = self.next_visible_after.get_mut(index) {
            *slot = found;
        }
        found
    }

    pub fn text(&self, start: usize, stop: usize) -> String {
        if start > stop || start >= self.source_token_count {
            return String::new();
        }
        (start..=stop.min(self.source_token_count.saturating_sub(1)))
            .filter_map(|index| self.get(index))
            .take_while(|token| token.token_type() != TOKEN_EOF)
            .map(|token| token.text_or_empty())
            .collect()
    }

    /// Concatenated text of every buffered token except EOF.
    pub fn text_all(&self) -> String {
        self.tokens()
            .filter(|token| token.token_type() != TOKEN_EOF)
            .map(|token| token.text_or_empty())
            .collect()
    }

    /// Returns and clears diagnostics emitted while producing requested tokens.
    pub fn drain_source_errors(&mut self) -> Vec<TokenSourceError> {
        let requested = self.requested_token_count.get();
        let ready = self
            .source_errors
            .partition_point(|buffered| buffered.token_index < requested);
        self.source_errors
            .drain(..ready)
            .map(|buffered| buffered.error)
            .collect()
    }

    pub const fn is_filled(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::token::HIDDEN_CHANNEL;
    use std::collections::VecDeque;

    #[derive(Debug)]
    struct VecTokenSource {
        tokens: VecDeque<TokenSpec>,
        index: usize,
    }

    impl TokenSource for VecTokenSource {
        fn next_token(&mut self, sink: &mut TokenSink<'_>) -> Result<TokenId, TokenStoreError> {
            let spec = self
                .tokens
                .pop_front()
                .unwrap_or_else(|| TokenSpec::eof(self.index, self.index, 1, self.index));
            self.index += 1;
            sink.push(spec)
        }

        fn line(&self) -> usize {
            1
        }

        fn column(&self) -> usize {
            self.index
        }

        fn source_name(&self) -> &'static str {
            "vec"
        }
    }

    #[derive(Debug)]
    struct ErrorTokenSource {
        tokens: VecDeque<(TokenSpec, Vec<TokenSourceError>)>,
        pending_errors: Vec<TokenSourceError>,
        index: usize,
    }

    impl TokenSource for ErrorTokenSource {
        fn next_token(&mut self, sink: &mut TokenSink<'_>) -> Result<TokenId, TokenStoreError> {
            let (spec, errors) = self.tokens.pop_front().unwrap_or_else(|| {
                (
                    TokenSpec::eof(self.index, self.index, 1, self.index),
                    Vec::new(),
                )
            });
            self.index += 1;
            self.pending_errors = errors;
            sink.push(spec)
        }

        fn line(&self) -> usize {
            1
        }

        fn column(&self) -> usize {
            self.index
        }

        fn source_name(&self) -> &'static str {
            "errors"
        }

        fn drain_errors(&mut self) -> Vec<TokenSourceError> {
            std::mem::take(&mut self.pending_errors)
        }
    }

    #[derive(Debug, Default)]
    struct StaleIdTokenSource {
        previous: Option<TokenId>,
    }

    impl TokenSource for StaleIdTokenSource {
        fn next_token(&mut self, sink: &mut TokenSink<'_>) -> Result<TokenId, TokenStoreError> {
            let emitted = sink.push(TokenSpec::explicit(1, "x"))?;
            Ok(self.previous.replace(emitted).unwrap_or(emitted))
        }

        fn line(&self) -> usize {
            1
        }

        fn column(&self) -> usize {
            0
        }

        fn source_name(&self) -> &'static str {
            "stale-id"
        }
    }

    fn source(tokens: Vec<TokenSpec>) -> VecTokenSource {
        VecTokenSource {
            tokens: tokens.into(),
            index: 0,
        }
    }

    #[test]
    fn stream_skips_hidden_channel_for_lookahead() {
        let mut stream = CommonTokenStream::new(source(vec![
            TokenSpec::explicit(1, "a"),
            TokenSpec::explicit(2, " ").with_channel(HIDDEN_CHANNEL),
            TokenSpec::explicit(3, "b"),
            TokenSpec::eof(3, 3, 1, 3),
        ]));
        assert_eq!(stream.la_token(1), 1);
        stream.consume();
        assert_eq!(stream.la_token(1), 3);
        assert_eq!(
            stream
                .lt(-1)
                .expect("look-behind token should be buffered")
                .token_type(),
            1
        );
    }

    #[test]
    #[allow(clippy::disallowed_methods)] // insta assertion macros unwrap internal I/O.
    fn hidden_tokens_follow_default_boundaries_and_preserve_source_order() {
        const COMMENTS: i32 = 2;
        let stream = CommonTokenStream::with_channel(
            source(vec![
                TokenSpec::explicit(1, "/*doc*/").with_channel(COMMENTS),
                TokenSpec::explicit(2, " ").with_channel(HIDDEN_CHANNEL),
                TokenSpec::explicit(3, "a"),
                TokenSpec::explicit(2, " ").with_channel(HIDDEN_CHANNEL),
                TokenSpec::explicit(1, "/*mid*/").with_channel(COMMENTS),
                TokenSpec::explicit(2, "\n").with_channel(HIDDEN_CHANNEL),
                TokenSpec::explicit(3, "b"),
                TokenSpec::explicit(3, "c"),
                TokenSpec::explicit(1, "/*end*/").with_channel(COMMENTS),
                TokenSpec::eof(9, 9, 1, 9),
            ]),
            COMMENTS,
        );
        let cursor = stream.index();
        let runs = (0..stream.token_count())
            .map(|index| {
                let left = stream
                    .hidden_tokens_to_left(index, None)
                    .map(|token| token.text_or_empty())
                    .collect::<Vec<_>>();
                let right = stream
                    .hidden_tokens_to_right(index, None)
                    .map(|token| token.text_or_empty())
                    .collect::<Vec<_>>();
                (index, left, right)
            })
            .collect::<Vec<_>>();
        insta::assert_compact_debug_snapshot!("adjacent_hidden_tokens", runs);
        let mut spaces = stream.hidden_tokens_to_left(6, Some(HIDDEN_CHANNEL));
        insta::assert_snapshot!(spaces.next_back().expect("last space").token_id().index(), @"5");
        insta::assert_snapshot!(spaces.next().expect("first space").token_id().index(), @"3");
        assert!(spaces.next().is_none());
        let comments = stream
            .hidden_tokens_to_right(2, Some(COMMENTS))
            .map(|token| token.text_or_empty())
            .collect::<String>();
        insta::assert_snapshot!(comments, @"/*mid*/");
        assert!(
            stream
                .hidden_tokens_to_left(6, Some(DEFAULT_CHANNEL))
                .next()
                .is_none()
        );
        assert!(
            stream
                .hidden_tokens_to_right(2, Some(DEFAULT_CHANNEL))
                .next()
                .is_none()
        );
        assert_eq!(stream.index(), cursor);
    }

    #[test]
    fn hidden_tokens_exclude_insertions_and_invalid_anchors() {
        let mut stream = CommonTokenStream::new(source(vec![
            TokenSpec::explicit(1, " ").with_channel(HIDDEN_CHANNEL),
            TokenSpec::eof(1, 1, 1, 1),
        ]));
        let inserted = stream
            .insert(TokenSpec::explicit(2, "missing").with_channel(HIDDEN_CHANNEL))
            .expect("inserted token should fit");
        assert!(
            stream
                .hidden_tokens_to_left(1, None)
                .eq(stream.tokens().take(1))
        );
        assert!(stream.hidden_tokens_to_right(1, None).next().is_none());
        for index in [inserted.index(), usize::MAX] {
            assert!(stream.hidden_tokens_to_left(index, None).next().is_none());
            assert!(stream.hidden_tokens_to_right(index, None).next().is_none());
        }
    }

    #[test]
    fn text_returns_empty_when_start_is_past_buffer() {
        let stream = CommonTokenStream::new(source(vec![
            TokenSpec::explicit(1, "a"),
            TokenSpec::eof(1, 1, 1, 1),
        ]));
        assert_eq!(stream.text(10, 12), "");
    }

    #[test]
    fn text_concatenates_borrowed_token_text() {
        let stream = CommonTokenStream::new(source(vec![
            TokenSpec::explicit(1, "a"),
            TokenSpec::explicit(2, "b"),
            TokenSpec::eof(2, 2, 1, 2),
        ]));
        assert_eq!(stream.text(0, 1), "ab");
        assert_eq!(stream.text_all(), "ab");
    }

    #[test]
    fn construction_rejects_stale_non_eof_token_id() {
        let error = CommonTokenStream::try_new(StaleIdTokenSource::default())
            .expect_err("a stale token ID must terminate buffering with an error");

        assert!(error.to_string().contains("return ID 1"));
        assert!(error.to_string().contains("returned ID 0"));
    }

    #[test]
    fn source_errors_remain_hidden_until_their_token_is_requested() {
        let trivia_error = TokenSourceError::new(1, 2, "token recognition error at: '?'");
        let suffix_error = TokenSourceError::new(1, 4, "token recognition error at: '@'");
        let mut stream = CommonTokenStream::new(ErrorTokenSource {
            tokens: [
                (TokenSpec::explicit(1, "x"), Vec::new()),
                (TokenSpec::explicit(2, "y"), Vec::new()),
                (
                    TokenSpec::explicit(3, " ").with_channel(HIDDEN_CHANNEL),
                    vec![trivia_error.clone()],
                ),
                (TokenSpec::eof(5, 5, 1, 5), vec![suffix_error.clone()]),
            ]
            .into(),
            pending_errors: Vec::new(),
            index: 0,
        });

        assert_eq!(stream.number_of_source_errors(), 2);
        assert!(stream.hidden_tokens_to_right(1, None).next().is_some());
        assert!(stream.drain_source_errors().is_empty());
        assert!(stream.hidden_tokens_to_left(3, None).next().is_some());
        assert!(stream.drain_source_errors().is_empty());
        assert_eq!(stream.token_type_at_index(1), 2);
        assert!(stream.drain_source_errors().is_empty());

        assert_eq!(stream.token_type_at_index(2), 3);
        assert_eq!(stream.drain_source_errors(), vec![trivia_error]);
        assert_eq!(stream.token_type_at_index(3), TOKEN_EOF);
        assert_eq!(stream.drain_source_errors(), vec![suffix_error]);
        assert_eq!(stream.number_of_source_errors(), 2);

        stream.refill();
        assert_eq!(stream.number_of_source_errors(), 0);
    }

    #[test]
    fn tokens_returns_borrowing_views() {
        let stream = CommonTokenStream::new(source(vec![
            TokenSpec::explicit(1, "a"),
            TokenSpec::explicit(2, "b"),
            TokenSpec::eof(2, 2, 1, 2),
        ]));
        assert_eq!(stream.tokens().len(), 3);
        assert_eq!(
            stream.tokens().next().map(|token| token.token_type()),
            Some(1)
        );
        assert_eq!(
            stream.tokens().next_back().map(|token| token.token_type()),
            Some(TOKEN_EOF)
        );
    }

    #[test]
    fn stream_tokens_exclude_parser_insertions_but_store_iterates_them() {
        let mut stream = CommonTokenStream::new(source(vec![
            TokenSpec::explicit(1, "a"),
            TokenSpec::eof(1, 1, 1, 1),
        ]));
        stream
            .insert(TokenSpec::explicit(2, "<missing token>"))
            .expect("synthetic token should fit");

        assert_eq!(stream.tokens().len(), 2);
        assert_eq!(stream.token_store().iter().len(), 3);
        assert_eq!(
            stream
                .token_store()
                .iter()
                .next_back()
                .and_then(|token| token.text()),
            Some("<missing token>")
        );
    }

    #[test]
    fn set_token_source_replaces_buffer_and_preserves_channel() {
        let mut stream = CommonTokenStream::with_channel(
            source(vec![
                TokenSpec::explicit(1, "old").with_channel(2),
                TokenSpec::eof(3, 3, 1, 3),
            ]),
            2,
        );

        stream.set_token_source(source(vec![
            TokenSpec::explicit(2, "new").with_channel(2),
            TokenSpec::eof(3, 3, 1, 3),
        ]));

        assert_eq!(stream.channel(), 2);
        assert_eq!(stream.index(), 0);
        assert_eq!(stream.number_of_source_errors(), 0);
        assert_eq!(stream.la_token(1), 2);
        assert_eq!(stream.text_all(), "new");
    }

    #[test]
    fn refill_reuses_mutated_token_source_in_place() {
        let mut stream = CommonTokenStream::new(source(vec![
            TokenSpec::explicit(1, "old"),
            TokenSpec::eof(3, 3, 1, 3),
        ]));
        let source = stream.token_source_mut();
        source.tokens = vec![TokenSpec::explicit(2, "new"), TokenSpec::eof(3, 3, 1, 3)].into();
        source.index = 0;

        stream.refill();

        assert_eq!(stream.index(), 0);
        assert_eq!(stream.number_of_source_errors(), 0);
        assert_eq!(stream.la_token(1), 2);
        assert_eq!(stream.text_all(), "new");
    }
}
