package com.github.asl.foundation.os

import android.content.ContentProvider
import android.content.ContentValues
import android.database.Cursor
import android.net.Uri

/**
 * Base [ContentProvider] supplying default [UnsupportedOperationException] stubs for standard
 * CRUD/MIME methods so RPC-only and file-streaming providers only override the entry points they
 * actually serve.
 */
abstract class BaseContentProvider(
    private val unsupportedMessage: String = "不支持该 ContentProvider 操作",
) : ContentProvider() {
    override fun onCreate(): Boolean = true

    override fun query(
        uri: Uri,
        projection: Array<out String>?,
        selection: String?,
        selectionArgs: Array<out String>?,
        sortOrder: String?,
    ): Cursor = unsupported()

    override fun getType(uri: Uri): String = unsupported()

    override fun insert(uri: Uri, values: ContentValues?): Uri = unsupported()

    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?): Int =
        unsupported()

    override fun update(
        uri: Uri,
        values: ContentValues?,
        selection: String?,
        selectionArgs: Array<out String>?,
    ): Int = unsupported()

    private fun unsupported(): Nothing = throw UnsupportedOperationException(unsupportedMessage)
}
