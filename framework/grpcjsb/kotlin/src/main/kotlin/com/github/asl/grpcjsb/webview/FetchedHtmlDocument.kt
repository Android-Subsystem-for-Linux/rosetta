package com.github.asl.grpcjsb.webview

/** Raw HTTP response snapshot returned by [WebViewDocumentFetcher] for `<head>` injection. */
class FetchedHtmlDocument(
    val statusCode: Int,
    val reasonPhrase: String,
    val contentType: String,
    val headers: Map<String, List<String>>,
    val body: String,
)
