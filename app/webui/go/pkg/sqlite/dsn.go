// Package sqlite normalizes SQLite DSNs and enforces WAL/foreign-key connection behavior.
package sqlite

import (
	"fmt"
	"net/url"
	"strings"
)

func NormalizeQuery(query url.Values) (url.Values, error) {
	qs := make(url.Values, len(query))
	for k, v := range query {
		if strings.EqualFold(k, "_pragma") {
			return nil, fmt.Errorf("unsupported legacy SQLite query parameter %q: use native go-sqlite3 query parameters", k)
		}
		if len(v) == 0 {
			continue
		}
		switch k {
		case "_auto_vacuum", "_vacuum":
			qs.Set("_auto_vacuum", v[0])
		case "_busy_timeout", "_timeout":
			qs.Set("_busy_timeout", v[0])
		case "_case_sensitive_like", "_cslike":
			qs.Set("_case_sensitive_like", v[0])
		case "_foreign_keys", "_fk":
			continue
		case "_locking_mode", "_locking":
			qs.Set("_locking_mode", v[0])
		case "_secure_delete":
			qs.Set("_secure_delete", v[0])
		case "_synchronous", "_sync":
			qs.Set("_synchronous", v[0])
		case "_journal_mode":
			qs.Set("_journal_mode", v[0])
		case "_cache_size":
			qs.Set("_cache_size", v[0])
		case "_txlock":
			qs.Set("_txlock", v[0])
		case "_query_only":
			qs.Set("_query_only", v[0])
		default:
			qs[k] = v
		}
	}
	return qs, nil
}

func HasParam(query url.Values, name string) bool {
	return strings.TrimSpace(query.Get(name)) != ""
}
