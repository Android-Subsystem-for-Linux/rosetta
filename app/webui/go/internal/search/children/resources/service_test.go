package resources

import (
	"context"
	"net/http"
	"net/http/httptest"
	"testing"

	"github.com/danielgtaylor/huma/v2"
	"github.com/danielgtaylor/huma/v2/adapters/humaecho"
	"github.com/go-openapi/testify/v2/assert"
	"github.com/go-openapi/testify/v2/require"
	"github.com/labstack/echo/v5"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/httpx"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

func TestSearchRegression(t *testing.T) {
	t.Parallel()

	e := echo.New()
	api := humaecho.NewWithGroup(e, e.Group("/api"), huma.DefaultConfig("test", "1"))

	type envIn struct {
		ID string `path:"id"`
	}
	type pageOut struct {
		Body map[string]any
	}

	huma.Register(api, huma.Operation{OperationID: "builds", Method: http.MethodGet, Path: "/agents/{id}/images/builds"}, func(_ context.Context, _ *envIn) (*pageOut, error) {
		return &pageOut{Body: map[string]any{
			"data": []map[string]any{
				{"id": "b1", "tags": []string{"app:latest"}, "status": "success", "environmentId": "0"},
			},
		}}, nil
	})
	huma.Register(api, huma.Operation{OperationID: "projects", Method: http.MethodGet, Path: "/agents/{id}/projects"}, func(_ context.Context, i *envIn) (*pageOut, error) {
		return &pageOut{Body: map[string]any{
			"data": []map[string]any{
				{"id": "p-" + i.ID, "name": "proj-" + i.ID, "status": "running", "environmentId": i.ID},
			},
		}}, nil
	})
	huma.Register(api, huma.Operation{OperationID: "containers", Method: http.MethodGet, Path: "/agents/{id}/containers"}, func(_ context.Context, i *envIn) (*pageOut, error) {
		return &pageOut{Body: map[string]any{
			"data": []map[string]any{
				{"id": "c-" + i.ID, "names": []string{"ctr-" + i.ID}, "state": "running", "environmentId": i.ID},
			},
		}}, nil
	})

	req := httptest.NewRequest(http.MethodGet, "/api/search?query=web", http.NoBody)
	scope := &httpx.EnvironmentScope{Handler: e, Request: req}

	ps := authz.NewPermissionSet()
	ps.AddEnv("env-a", authz.PermProjectsList)
	ps.AddEnv("env-b", authz.PermImagesList, authz.PermContainersList)

	// 1. Single remote agent build overrides local "0" environmentId with the requested agent ID.
	results, failures := Search(t.Context(), Request{
		Scope:           scope,
		Permissions:     ps,
		Query:           "app",
		Environments:    []string{"env-a", "env-b"},
		Types:           []string{"image-build"},
		Limit:           8,
		MaxEnvironments: 10,
	})
	require.Empty(t, failures)
	require.Len(t, results, 1)
	assert.Equal(t, "env-b", results[0].EnvironmentID)

	// 3. MaxEnvironments applies after per-resource permission filtering (limit=1 finds project in env-a and container in env-b).
	results, failures = Search(t.Context(), Request{
		Scope:           scope,
		Permissions:     ps,
		Query:           "e",
		Environments:    []string{"env-a", "env-b"},
		Types:           []string{"project", "container"},
		Limit:           8,
		MaxEnvironments: 1,
	})
	require.Empty(t, failures)
	assert.ElementsMatch(t, []types.ResourceSearchResult{
		{Type: "container", ID: "c-env-b", Name: "ctr-env-b", Detail: "running", EnvironmentID: "env-b"},
		{Type: "project", ID: "p-env-a", Name: "proj-env-a", Detail: "running", EnvironmentID: "env-a"},
	}, results)
}
