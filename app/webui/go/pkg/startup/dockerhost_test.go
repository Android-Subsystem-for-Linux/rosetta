package startup

import (
	"io/fs"
	"testing"

	"github.com/go-openapi/testify/v2/assert"
)

func TestResolveDockerHost(t *testing.T) {
	stat := func(string) (fs.FileInfo, error) { return nil, fs.ErrNotExist }
	assert.Equal(t, "tcp://docker:2375", ResolveDockerHost("tcp://docker:2375", stat))
	assert.Equal(t, "unix:///data/docker.sock", ResolveDockerHost("unix:///data/docker.sock", stat))
	assert.Equal(t, "", ResolveDockerHost("", stat))
}
