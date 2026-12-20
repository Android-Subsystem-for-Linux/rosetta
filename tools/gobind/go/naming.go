package main

import (
	"fmt"
	"unicode"
)

// goToKotlinIdent converts a Go identifier to Kotlin lowerCamelCase while
// preserving trailing acronyms (e.g. ID -> id, CPUFeatures -> cpuFeatures,
// MemoryFD -> memoryFD, OpenAssetFD -> openAssetFD).
func goToKotlinIdent(name string) string {
	if name == "" {
		return ""
	}
	runes := []rune(name)
	if !unicode.IsUpper(runes[0]) {
		return name
	}

	upperPrefix := 0
	for upperPrefix < len(runes) && unicode.IsUpper(runes[upperPrefix]) {
		upperPrefix++
	}

	if upperPrefix == len(runes) {
		for i := range runes {
			runes[i] = unicode.ToLower(runes[i])
		}
		return string(runes)
	}

	if upperPrefix == 1 {
		runes[0] = unicode.ToLower(runes[0])
		return string(runes)
	}

	// Leading acronym followed by lowercase or digit (e.g. CPUFeatures -> cpuFeatures,
	// HTTP2Client -> http2Client): keep the last uppercase letter when followed by a
	// lowercase letter, otherwise lowercase the entire prefix.
	lowerCount := upperPrefix - 1
	if !unicode.IsLower(runes[upperPrefix]) {
		lowerCount = upperPrefix
	}
	for i := range lowerCount {
		runes[i] = unicode.ToLower(runes[i])
	}
	return string(runes)
}

func goParamName(raw string, index int) string {
	if raw == "" || raw == "_" {
		return fmt.Sprintf("arg%d", index)
	}
	return raw
}
