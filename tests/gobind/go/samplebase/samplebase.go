package samplebase

import "context"

// MetaRecord is a cross-package POD record embedded by sample records.
//
//gobind:record
type MetaRecord struct {
	Label   string
	Version uint32
}

//gobind:export
type BaseReader interface {
	ReadLabel(ctx context.Context, key string) (string, error)
}

//gobind:export
type BaseWriter interface {
	WriteTag(tag string)
}

//gobind:export
type CombinedHost interface {
	BaseReader
	BaseWriter
}
