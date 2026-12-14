// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026 Konstantin Vyatkin
use antlr4_runtime::{HIDDEN_CHANNEL, ParserSemCtx, Token, TokenSource};

use crate::generated::type_script_parser::{
    CLOSE_BRACE, FUNCTION, INTERFACE, LINE_TERMINATOR, MULTI_LINE_COMMENT, OPEN_BRACE,
    TypeScriptParserHooks, WHITE_SPACES,
};

#[derive(Clone, Copy, Debug, Default)]
pub struct TypeScriptParserBase;

impl TypeScriptParserBase {
    fn has_line_terminator_ahead<S>(ctx: &ParserSemCtx<'_, S>) -> bool
    where
        S: TokenSource,
    {
        // Include custom channels so the guard checks the immediate neighbor.
        // If it's whitespace, upstream reads one more token without a channel check.
        let mut left = ctx.hidden_tokens_to_left(ctx.input_index(), None);
        let Some(mut token) = left.next_back() else {
            return false;
        };
        if token.channel() != HIDDEN_CHANNEL {
            return false;
        }
        if token.token_type() == WHITE_SPACES {
            let Some(previous) = left.next_back() else {
                return false;
            };
            token = previous;
        }
        token.token_type() == LINE_TERMINATOR
            || (token.token_type() == MULTI_LINE_COMMENT
                && token.text_or_empty().contains(['\r', '\n']))
    }

    fn immediate_hidden_token_is<S>(ctx: &ParserSemCtx<'_, S>, token_type: i32) -> bool
    where
        S: TokenSource,
    {
        ctx.hidden_tokens_to_left(ctx.input_index(), None)
            .next_back()
            .is_some_and(|token| {
                token.channel() == HIDDEN_CHANNEL && token.token_type() == token_type
            })
    }
}

impl TypeScriptParserHooks for TypeScriptParserBase {
    fn p<S>(&mut self, ctx: &mut ParserSemCtx<'_, S>, expected: &str) -> bool
    where
        S: TokenSource,
    {
        ctx.token_text(-1)
            .is_some_and(|token| token.text() == Some(expected))
    }

    fn n<S>(&mut self, ctx: &mut ParserSemCtx<'_, S>, expected: &str) -> bool
    where
        S: TokenSource,
    {
        ctx.token_text(1)
            .is_some_and(|token| token.text() == Some(expected))
    }

    fn not_line_terminator<S>(&mut self, ctx: &mut ParserSemCtx<'_, S>) -> bool
    where
        S: TokenSource,
    {
        !Self::immediate_hidden_token_is(ctx, LINE_TERMINATOR)
    }

    fn line_terminator_ahead<S>(&mut self, ctx: &mut ParserSemCtx<'_, S>) -> bool
    where
        S: TokenSource,
    {
        Self::has_line_terminator_ahead(ctx)
    }

    fn not_open_brace_and_not_function_and_not_interface<S>(
        &mut self,
        ctx: &mut ParserSemCtx<'_, S>,
    ) -> bool
    where
        S: TokenSource,
    {
        !matches!(ctx.la(1), OPEN_BRACE | FUNCTION | INTERFACE)
    }

    fn close_brace<S>(&mut self, ctx: &mut ParserSemCtx<'_, S>) -> bool
    where
        S: TokenSource,
    {
        ctx.la(1) == CLOSE_BRACE
    }
}
