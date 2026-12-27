package snapshots

import (
	"database/sql"
	"os"
	"path/filepath"
	"slices"
	"syscall"
	"testing"

	"github.com/go-openapi/testify/v2/require"
	_ "github.com/mattn/go-sqlite3"

	mobyContainer "github.com/moby/moby/api/types/container"
	mobyMount "github.com/moby/moby/api/types/mount"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/common"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/rustic"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

func TestSnapshotSourceFilesSkipLiveAndProjectFiles(t *testing.T) {
	root := t.TempDir()
	stage := filepath.Join(root, ".arcane-snapshot-stage")
	require.NoError(t, os.Mkdir(stage, 0o700))
	for _, name := range []string{RecoveryRequestName, "settings.txt", "webui.francis.db"} {
		require.NoError(t, os.WriteFile(filepath.Join(root, name), []byte("data"), 0o600))
	}
	require.NoError(t, os.Symlink("settings.txt", filepath.Join(root, "link")))
	db, err := sql.Open("sqlite3", filepath.Join(root, "webui.db"))
	require.NoError(t, err)
	t.Cleanup(func() { _ = db.Close() })
	_, err = db.ExecContext(t.Context(), "PRAGMA journal_mode=WAL; CREATE TABLE evidence (id TEXT); INSERT INTO evidence VALUES ('committed')")
	require.NoError(t, err)
	require.NoError(t, os.Chmod(filepath.Join(root, "webui.db"), 0o640))
	projects := filepath.Join(root, "projects")
	require.NoError(t, os.Mkdir(projects, 0o700))
	composePath := filepath.Join(projects, "compose.yaml")
	require.NoError(t, os.WriteFile(composePath, []byte("services: {}"), 0o600))
	layout := backupSourceLayout{
		dataDirectory:     root,
		databaseName:      "webui.db",
		projectsDirectory: projects,
		projectsPath:      snapshotDataPath + "/projects",
		excludes:          []string{".arcane-snapshot-*", RecoveryRequestName, "webui.db-wal", "webui.db-shm", "webui.db-journal", "webui.francis.db-wal"},
	}
	type attributes struct {
		modTime int64
		size    int64
		mode    uint32
	}
	walk := func() map[string]attributes {
		files, walkErr := snapshotSourceFiles(t.Context(), layout)
		require.NoError(t, walkErr)
		result := make(map[string]attributes, len(files))
		for filePath, entry := range files {
			result[filePath] = attributes{size: entry.Size, mode: entry.UnixMode, modTime: entry.ModTimeUnixNano}
		}
		return result
	}
	before := walk()
	require.NotContains(t, before, projects)
	require.NotContains(t, before, filepath.Join(root, "webui.db"))
	require.NotContains(t, before, filepath.Join(root, "webui.db-wal"))
	require.NotContains(t, before, filepath.Join(root, "webui.francis.db"))
	require.NotContains(t, before, stage)
	require.Contains(t, before, filepath.Join(root, "settings.txt"))
	require.NoError(t, os.WriteFile(composePath, []byte("services: {app: {image: nginx}}"), 0o600))
	require.NoError(t, os.WriteFile(filepath.Join(projects, "app.log"), []byte("live"), 0o600))
	require.NoError(t, os.WriteFile(filepath.Join(root, "webui.francis.db"), []byte("health check"), 0o600))
	require.NoError(t, stageDatabase(t.Context(), db, filepath.Join(root, "webui.db"), filepath.Join(stage, "webui.db")))
	require.Equal(t, before, walk())
	require.NoError(t, os.WriteFile(filepath.Join(root, "settings.txt"), []byte("changed"), 0o600))
	require.NotEqual(t, before, walk())
	info, err := os.Stat(filepath.Join(stage, "webui.db"))
	require.NoError(t, err)
	require.Equal(t, os.FileMode(0o640), info.Mode().Perm())
	original, err := os.Stat(filepath.Join(root, "webui.db"))
	require.NoError(t, err)
	require.Equal(t, original.Sys().(*syscall.Stat_t).Uid, info.Sys().(*syscall.Stat_t).Uid)
	require.Equal(t, original.Sys().(*syscall.Stat_t).Gid, info.Sys().(*syscall.Stat_t).Gid)
	staged, err := sql.Open("sqlite3", filepath.Join(stage, "webui.db"))
	require.NoError(t, err)
	t.Cleanup(func() { _ = staged.Close() })
	var id string
	require.NoError(t, staged.QueryRowContext(t.Context(), "SELECT id FROM evidence").Scan(&id))
	require.Equal(t, "committed", id)
}

func TestProjectFilesFromSnapshot(t *testing.T) {
	tests := []struct {
		name     string
		files    []string
		layout   snapshotLayout
		expected []string
	}{
		{
			name: "version 1 snapshot root",
			files: []string{
				"/.webui-recovery.json", "/webui.db", "/webui.db-wal", "/templates/demo.yaml",
				"/projects/demo/docker-compose.yaml", "/projects/demo/.env", "/projects/demo/data/", "/projects/demo/.env",
			},
			layout:   snapshotLayout{dataPath: "/", projectsPath: "/projects", databaseName: "webui.db"},
			expected: []string{"demo/.env", "demo/docker-compose.yaml"},
		},
		{
			name: "legacy snapshot and custom projects root",
			files: []string{
				"/app/data/.webui-recovery.json", "/app/data/webui.db", "/app/data/custom/projects/nested/app/compose.yaml",
				"/app/data/projects/ignored/compose.yaml",
			},
			layout:   snapshotLayout{dataPath: "/app/data", projectsPath: "/app/data/custom/projects", databaseName: "webui.db"},
			expected: []string{"nested/app/compose.yaml"},
		},
		{
			name: "projects directory is data root",
			files: []string{
				"/data/.webui-recovery.json", "/data/.webui-recovery-request.json", "/data/custom.db", "/data/custom.db-shm", "/data/demo/config.yaml",
			},
			layout:   snapshotLayout{dataPath: "/data", projectsPath: "/data", databaseName: "custom.db"},
			expected: []string{"demo/config.yaml"},
		},
		{
			name: "external projects keep database-like names",
			files: []string{
				"/data/.webui-recovery.json", "/data/webui.db", "/projects/webui.db", "/projects/demo/compose.yaml",
			},
			layout:   snapshotLayout{dataPath: "/data", projectsPath: "/projects", databaseName: "webui.db"},
			expected: []string{"demo/compose.yaml", "webui.db"},
		},
	}
	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			entries := projectEntriesFromSnapshot(test.files, test.layout, "", true)
			actual := make([]string, 0, len(entries))
			for _, entry := range entries {
				if !entry.IsDirectory {
					actual = append(actual, entry.Path)
				}
			}
			slices.Sort(actual)
			require.Equal(t, test.expected, actual)
		})
	}
}

func TestProjectsRelativePathFromManifest(t *testing.T) {
	tests := []struct {
		name              string
		databaseURL       string
		projectsDirectory string
		expected          string
		errorContains     string
	}{
		{name: "absolute database path", databaseURL: "file:/app/data/webui.db", projectsDirectory: "/app/data/historical", expected: "historical"},
		{name: "relative default database path", databaseURL: "file:data/webui.db", projectsDirectory: "/app/data/historical", expected: "historical"},
		{name: "projects mapping", databaseURL: "file:/app/data/webui.db", projectsDirectory: "/app/data/historical:/host/projects", expected: "historical"},
		{name: "data root", databaseURL: "file:/app/data/webui.db", projectsDirectory: "/app/data", expected: ""},
		{name: "outside data", databaseURL: "file:/app/data/webui.db", projectsDirectory: "/srv/projects", errorContains: errProjectsOutsideData.Error()},
	}
	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			manifest := types.RecoveryManifest{Environment: map[string]string{
				"WEBUI_DATABASE_URL":       test.databaseURL,
				"WEBUI_PROJECTS_DIRECTORY": test.projectsDirectory,
			}}
			relative, err := projectsRelativePathFromManifest(manifest)
			if test.errorContains != "" {
				require.ErrorContains(t, err, test.errorContains)
				return
			}
			require.NoError(t, err)
			require.Equal(t, test.expected, relative)
		})
	}
}

func TestProjectEntriesFromSnapshotSynthesizesFoldersAndExcludesProtectedData(t *testing.T) {
	entries := projectEntriesFromSnapshot([]string{
		"/.webui-recovery.json",
		"/.webui-recovery-request.json",
		"/webui.db",
		"/webui.db-wal",
		"/webui.db-shm",
		"/webui.db-journal",
		"/demo/nested/compose.yaml",
		"/z.txt",
	}, snapshotLayout{dataPath: "/", projectsPath: "/", databaseName: "webui.db"}, "", false)
	require.Equal(t, []types.BackupFileEntry{
		{Path: "demo", Name: "demo", IsDirectory: true},
		{Path: "z.txt", Name: "z.txt"},
	}, entries)
}

func TestProjectEntriesFromSnapshotNestedBrowse(t *testing.T) {
	entries := projectEntriesFromSnapshot([]string{
		"/app/data/custom/projects/demo/nested/",
		"/app/data/custom/projects/demo/compose.yaml",
	}, snapshotLayout{dataPath: "/app/data", projectsPath: "/app/data/custom/projects", databaseName: "webui.db"}, "demo", false)
	require.Equal(t, []types.BackupFileEntry{
		{Path: "demo/nested", Name: "nested", IsDirectory: true},
		{Path: "demo/compose.yaml", Name: "compose.yaml"},
	}, entries)
}

func TestNormalizeSystemBackupSelection(t *testing.T) {
	snapshot := systemBackupSnapshot{
		layout: snapshotLayout{dataPath: "/data", projectsPath: "/data/historical", databaseName: "webui.db"},
		entries: []types.BackupFileEntry{
			{Path: "demo", Name: "demo", IsDirectory: true},
			{Path: "demo/compose.yaml", Name: "compose.yaml"},
		},
	}
	selected, err := normalizeSystemBackupSelection(types.BackupRestoreSelection{SelectAll: true}, snapshot)
	require.NoError(t, err)
	require.Equal(t, []types.BackupFileEntry{{Path: "", Name: "historical", IsDirectory: true}}, selected)

	_, err = normalizeSystemBackupSelection(
		types.BackupRestoreSelection{SelectAll: true, Paths: []string{"demo"}},
		snapshot,
	)
	require.ErrorContains(t, err, "cannot be combined")

	selected, err = normalizeSystemBackupSelection(
		types.BackupRestoreSelection{Paths: []string{"demo/compose.yaml", "demo"}},
		snapshot,
	)
	require.NoError(t, err)
	require.Equal(t, []types.BackupFileEntry{{Path: "demo", Name: "demo", IsDirectory: true}}, selected)

	snapshot.layout.projectsPath = snapshot.layout.dataPath
	selected, err = normalizeSystemBackupSelection(types.BackupRestoreSelection{SelectAll: true}, snapshot)
	require.NoError(t, err)
	require.Equal(t, []types.BackupFileEntry{{Path: "demo", Name: "demo", IsDirectory: true}}, selected)
}

func TestSnapshotLayoutFromManifest(t *testing.T) {
	legacy := map[string]string{"DATABASE_URL": "file:/app/data/webui.db", "PROJECTS_DIRECTORY": "/app/data/projects"}
	tests := []struct {
		expected      snapshotLayout
		name          string
		root          string
		errorContains string
		manifest      types.RecoveryManifest
	}{
		{
			name: "version 1 projects inside data", manifest: types.RecoveryManifest{FormatVersion: 1, Environment: legacy}, root: "/",
			expected: snapshotLayout{dataPath: "/", projectsPath: "/projects", databaseName: "webui.db", databaseURL: "file:/app/data/webui.db"},
		},
		{
			name:     "version 1 projects outside data are omitted",
			manifest: types.RecoveryManifest{FormatVersion: 1, Environment: map[string]string{"DATABASE_URL": "file:/app/data/webui.db", "WEBUI_PROJECTS_DIRECTORY": "/srv/projects"}},
			root:     "/app/data", expected: snapshotLayout{dataPath: "/app/data", databaseName: "webui.db", databaseURL: "file:/app/data/webui.db"},
		},
		{
			name: "version 2 external projects", manifest: types.RecoveryManifest{FormatVersion: 2, DataPath: "/data", ProjectsPath: "/projects", DatabasePath: "webui.db"}, root: "/data",
			expected: snapshotLayout{dataPath: "/data", projectsPath: "/projects", databaseName: "webui.db"},
		},
		{
			name: "version 2 mismatched root", manifest: types.RecoveryManifest{FormatVersion: 2, DataPath: "/data", ProjectsPath: "/projects", DatabasePath: "webui.db"}, root: "/",
			errorContains: "records data path /data but was found at /",
		},
		{
			name: "version 2 traversal", manifest: types.RecoveryManifest{FormatVersion: 2, DataPath: "/data", ProjectsPath: "/../etc", DatabasePath: "webui.db"}, root: "/data",
			errorContains: "invalid projects path",
		},
		{
			name: "version 2 malformed database path", manifest: types.RecoveryManifest{FormatVersion: 2, DataPath: "/data", ProjectsPath: "/data", DatabasePath: ""}, root: "/data",
			errorContains: "invalid database path",
		},
		{
			name: "version 4 leaves projects out",
			manifest: types.RecoveryManifest{
				FormatVersion: 4, DataPath: "/data", DatabasePath: "webui.db", ExcludedProjectRoots: []string{"projects", "stacks/extra"},
			},
			root:          "/data",
			expected:      snapshotLayout{dataPath: "/data", projectsPath: "", databaseName: "webui.db", excludedRoots: []string{"projects", "stacks/extra"}},
			errorContains: "",
		},
		{name: "unsupported version", manifest: types.RecoveryManifest{FormatVersion: 5}, root: "/data", expected: snapshotLayout{}, errorContains: "unsupported format 5"},
	}
	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			layout, err := snapshotLayoutFromManifest(test.manifest, test.root)
			if test.errorContains != "" {
				require.ErrorContains(t, err, test.errorContains)
				return
			}
			require.NoError(t, err)
			require.Equal(t, test.expected, layout)
		})
	}
}

func TestSnapshotLayoutProtectsDataFiles(t *testing.T) {
	overlapping := snapshotLayout{dataPath: "/data", projectsPath: "/data", databaseName: "webui.db"}
	require.True(t, overlapping.protected("webui.db-wal"))
	require.True(t, overlapping.protected("webui.francis.db"))
	require.True(t, overlapping.protected("webui.francis.db-shm"))
	require.True(t, overlapping.protected(".webui-recovery.json"))
	require.False(t, overlapping.protected("demo/webui.db"))
	nested := snapshotLayout{dataPath: "/data", projectsPath: "/data/projects", databaseName: "webui.db"}
	require.False(t, nested.protected("webui.db"))
	external := snapshotLayout{dataPath: "/data", projectsPath: "/projects", databaseName: "webui.db"}
	require.False(t, external.protected(".webui-recovery.json"))
	require.Empty(t, snapshotLayout{dataPath: "/data"}.projectsPath)
}

func TestProjectsSnapshotPath(t *testing.T) {
	tests := []struct {
		name          string
		data          string
		projects      string
		expected      string
		errorContains string
		external      bool
	}{
		{name: "inside data", data: "/app/data", projects: "/app/data/projects", expected: "/data/projects"},
		{name: "nested deeper", data: "/app/data", projects: "/app/data/custom/projects/", expected: "/data/custom/projects"},
		{name: "equal to data", data: "/app/data", projects: "/app/data", expected: "/data"},
		{name: "external bind", data: "/app/data", projects: "/host/path/to/projects", expected: "/projects", external: true},
		{name: "sibling with shared prefix", data: "/app/data", projects: "/app/datasets", expected: "/projects", external: true},
		{name: "ancestor of data", data: "/app/data", projects: "/app", errorContains: "contains Arcane's data directory"},
	}
	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			projectsPath, external, err := projectsSnapshotPath(test.data, test.projects)
			if test.errorContains != "" {
				require.ErrorContains(t, err, test.errorContains)
				return
			}
			require.NoError(t, err)
			require.Equal(t, test.expected, projectsPath)
			require.Equal(t, test.external, external)
		})
	}
}

func TestNestedDataPath(t *testing.T) {
	tests := []struct {
		name          string
		expected      string
		errorContains string
		mounts        []mobyContainer.MountPoint
		nested        bool
	}{
		{
			name: "data directory inside projects bind on the host",
			mounts: []mobyContainer.MountPoint{
				{Type: mobyMount.TypeBind, Source: "/volume4/docker/dsm/arcane/data", Destination: "/app/data", RW: true},
				{Type: mobyMount.TypeBind, Source: "/volume4/docker/dsm", Destination: "/volume4/docker/dsm", RW: true},
			},
			expected: "arcane/data",
			nested:   true,
		},
		{
			name: "same host directory",
			mounts: []mobyContainer.MountPoint{
				{Type: mobyMount.TypeBind, Source: "/host/shared", Destination: "/app/data", RW: true},
				{Type: mobyMount.TypeBind, Source: "/host/shared/", Destination: "/volume4/docker/dsm", RW: true},
			},
			nested:        true,
			errorContains: "same host directory",
		},
		{
			name: "sibling with shared prefix",
			mounts: []mobyContainer.MountPoint{
				{Type: mobyMount.TypeBind, Source: "/host/projects-data", Destination: "/app/data", RW: true},
				{Type: mobyMount.TypeBind, Source: "/host/projects", Destination: "/volume4/docker/dsm", RW: true},
			},
		},
		{
			name: "unrelated binds",
			mounts: []mobyContainer.MountPoint{
				{Type: mobyMount.TypeBind, Source: "/host/data", Destination: "/app/data", RW: true},
				{Type: mobyMount.TypeBind, Source: "/host/projects", Destination: "/volume4/docker/dsm", RW: true},
			},
		},
		{
			name: "volume data mount beside bind projects",
			mounts: []mobyContainer.MountPoint{
				{Type: mobyMount.TypeVolume, Name: "arcane-data", Destination: "/app/data", RW: true},
				{Type: mobyMount.TypeBind, Source: "/host/projects", Destination: "/volume4/docker/dsm", RW: true},
			},
		},
		{
			name: "data subpath inside the projects volume",
			mounts: []mobyContainer.MountPoint{
				{Type: mobyMount.TypeVolume, Name: "shared", Destination: "/volume4/docker/dsm", RW: true},
				{Type: mobyMount.TypeVolume, Name: "shared", Destination: "/app/data", RW: true},
			},
			nested:        true,
			errorContains: "same host directory",
		},
		{
			name: "different volumes",
			mounts: []mobyContainer.MountPoint{
				{Type: mobyMount.TypeVolume, Name: "arcane-data", Destination: "/app/data", RW: true},
				{Type: mobyMount.TypeVolume, Name: "projects", Destination: "/volume4/docker/dsm", RW: true},
			},
		},
		{name: "host development without mounts"},
	}
	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			relative, nested, err := nestedDataPath(test.mounts, "/app/data", "/volume4/docker/dsm")
			if test.errorContains != "" {
				require.ErrorContains(t, err, test.errorContains)
			} else {
				require.NoError(t, err)
			}
			require.Equal(t, test.nested, nested)
			require.Equal(t, test.expected, relative)
		})
	}
}

func TestRestoreTarget(t *testing.T) {
	mounts := []mobyContainer.MountPoint{
		{Type: mobyMount.TypeVolume, Name: "arcane-data", Destination: "/app/data", RW: true},
		{Type: mobyMount.TypeBind, Source: "/host/projects", Destination: "/app/data/projects", RW: true},
		{Type: mobyMount.TypeBind, Source: "/host/templates", Destination: "/app/data/templates", RW: true},
		{Type: mobyMount.TypeBind, Source: "/host/ro", Destination: "/mnt/ro", RW: false},
	}
	target, err := restoreTarget(mounts, "/app/data/custom/projects", "/restore-projects", "")
	require.NoError(t, err)
	require.Equal(t, "/restore-projects/custom/projects", target.Path)
	require.Equal(t, []mobyMount.Mount{{Type: mobyMount.TypeVolume, Source: "arcane-data", Target: "/restore-projects"}}, target.Mounts)

	data, err := restoreTarget(mounts, "/app/data", "/restore", "/app/data/projects")
	require.NoError(t, err)
	require.Equal(t, "/restore", data.Path)
	require.Equal(t, []mobyMount.Mount{
		{Type: mobyMount.TypeVolume, Source: "arcane-data", Target: "/restore"},
		{Type: mobyMount.TypeBind, Source: "/host/templates", Target: "/restore/templates"},
	}, data.Mounts)

	_, err = restoreTarget(mounts, "/mnt/ro/projects", "/restore-projects", "")
	require.ErrorContains(t, err, "mounted read-only")
	_, err = restoreTarget(mounts, "/opt/projects", "/restore-projects", "")
	require.ErrorContains(t, err, "must be mounted into the Arcane container")
}

func TestRestoreStages(t *testing.T) {
	mounts := []mobyContainer.MountPoint{
		{Type: mobyMount.TypeVolume, Name: "arcane-data", Destination: "/app/data", RW: true},
		{Type: mobyMount.TypeBind, Source: "/host/nested", Destination: "/app/data/projects", RW: true},
		{Type: mobyMount.TypeBind, Source: "/host/external", Destination: "/srv/projects", RW: true},
	}
	repository := types.RecoveryRestoreRepository{Environment: []string{"RUSTIC_REPOSITORY=/repository"}}
	dataVolume := mobyMount.Mount{Type: mobyMount.TypeVolume, Source: "arcane-data", Target: "/restore"}
	nested := mobyMount.Mount{Type: mobyMount.TypeBind, Source: "/host/nested", Target: "/restore/projects"}

	t.Run("projects covered by data restore", func(t *testing.T) {
		layout := snapshotLayout{dataPath: "/data", projectsPath: "/data/projects", databaseName: "webui.db"}
		stages, err := restoreStages(RestoreTarget{Mounts: mounts, DataDirectory: "/app/data"}, []string{"/app/data/projects"}, repository, "snap", layout)
		require.NoError(t, err)
		require.Equal(
			t,
			[]types.RecoveryRestoreStage{
				{
					Repository: repository,
					SnapshotID: "snap",
					SourcePath: "/data",
					Target: types.RecoveryRestoreTarget{
						Mounts: []mobyMount.Mount{
							dataVolume,
							nested,
						},
						Path: "/restore",
					},
				},
			},
			stages,
		)
	})
	t.Run("external projects restore separately", func(t *testing.T) {
		layout := snapshotLayout{dataPath: "/data", projectsPath: "/projects", databaseName: "webui.db"}
		stages, err := restoreStages(RestoreTarget{Mounts: mounts, DataDirectory: "/app/data"}, []string{"/srv/projects"}, repository, "snap", layout)
		require.NoError(t, err)
		require.Len(t, stages, 2)
		require.Equal(t, "/data", stages[0].SourcePath)
		require.Equal(t, []mobyMount.Mount{dataVolume, nested}, stages[0].Target.Mounts)
		require.Equal(t, "/projects", stages[1].SourcePath)
		require.Equal(
			t,
			types.RecoveryRestoreTarget{
				Mounts: []mobyMount.Mount{
					{
						Type:   mobyMount.TypeBind,
						Source: "/host/external",
						Target: "/restore-projects",
					},
				},
				Path: "/restore-projects",
			},
			stages[1].Target,
		)
	})
	t.Run("changed projects directory excludes the nested mount from the data stage", func(t *testing.T) {
		layout := snapshotLayout{dataPath: "/", projectsPath: "/projects", databaseName: "webui.db"}
		stages, err := restoreStages(RestoreTarget{Mounts: mounts, DataDirectory: "/app/data"}, []string{"/app/data/projects"}, repository, "snap", layout)
		require.NoError(t, err)
		require.Len(t, stages, 1)
		require.Equal(t, []mobyMount.Mount{dataVolume, nested}, stages[0].Target.Mounts)

		external := snapshotLayout{dataPath: "/data", projectsPath: "/projects", databaseName: "webui.db"}
		stages, err = restoreStages(RestoreTarget{Mounts: mounts, DataDirectory: "/app/data"}, []string{"/app/data/projects"}, repository, "snap", external)
		require.NoError(t, err)
		require.Len(t, stages, 2)
		require.Equal(t, []mobyMount.Mount{dataVolume}, stages[0].Target.Mounts)
		require.Equal(
			t,
			types.RecoveryRestoreTarget{
				Mounts: []mobyMount.Mount{
					{
						Type:   mobyMount.TypeBind,
						Source: "/host/nested",
						Target: "/restore-projects",
					},
				},
				Path: "/restore-projects",
			},
			stages[1].Target,
		)

		stages, err = restoreStages(RestoreTarget{Mounts: mounts, DataDirectory: "/app/data"}, []string{"/app/data/custom/projects"}, repository, "snap", external)
		require.NoError(t, err)
		require.Len(t, stages, 2)
		require.Equal(t, []mobyMount.Mount{dataVolume, nested}, stages[0].Target.Mounts)
		require.Equal(
			t,
			types.RecoveryRestoreTarget{
				Mounts: []mobyMount.Mount{
					{
						Type:   mobyMount.TypeVolume,
						Source: "arcane-data",
						Target: "/restore-projects",
					},
				},
				Path: "/restore-projects/custom/projects",
			},
			stages[1].Target,
		)
	})
	t.Run("version 1 backup without projects is staged around the current projects folder", func(t *testing.T) {
		layout := snapshotLayout{dataPath: "/app/data", databaseName: "webui.db"}
		stages, err := restoreStages(RestoreTarget{Mounts: mounts, DataDirectory: "/app/data"}, []string{"/app/data/projects"}, repository, "snap", layout)
		require.NoError(t, err)
		require.Equal(t, []types.RecoveryRestoreStage{{
			Swap:       &types.RecoveryRestoreSwap{Directory: "/app/data", ID: "snap", Preserve: []string{rustic.TrustBundleName, "projects"}},
			Target:     types.RecoveryRestoreTarget{Mounts: []mobyMount.Mount{dataVolume}, Path: "/restore/.arcane-snapshot-restore-snap"},
			SnapshotID: "snap",
			SourcePath: "/app/data",
			Globs:      []string{"!/" + rustic.TrustBundleName, "!/" + rustic.TrustBundleName + "/**", "!/projects", "!/projects/**"},
			Repository: repository,
		}}, stages)
	})
	t.Run("projects at data root cannot move", func(t *testing.T) {
		layout := snapshotLayout{dataPath: "/data", projectsPath: "/data", databaseName: "webui.db"}
		_, err := restoreStages(RestoreTarget{Mounts: mounts, DataDirectory: "/app/data"}, []string{"/srv/projects"}, repository, "snap", layout)
		require.ErrorContains(t, err, "keeps projects in Arcane's data directory")
		stages, err := restoreStages(RestoreTarget{Mounts: mounts, DataDirectory: "/app/data"}, []string{"/app/data"}, repository, "snap", layout)
		require.NoError(t, err)
		require.Len(t, stages, 1)
	})
	t.Run("unmounted destination fails", func(t *testing.T) {
		layout := snapshotLayout{dataPath: "/data", projectsPath: "/projects", databaseName: "webui.db"}
		_, err := restoreStages(RestoreTarget{Mounts: mounts, DataDirectory: "/app/data"}, []string{"/opt/projects"}, repository, "snap", layout)
		require.ErrorContains(t, err, "/opt/projects must be mounted")
	})
	t.Run("data directory inside projects on the host fails", func(t *testing.T) {
		hostNested := []mobyContainer.MountPoint{
			{Type: mobyMount.TypeBind, Source: "/volume4/docker/dsm/arcane/data", Destination: "/app/data", RW: true},
			{Type: mobyMount.TypeBind, Source: "/volume4/docker/dsm", Destination: "/volume4/docker/dsm", RW: true},
		}
		layout := snapshotLayout{dataPath: "/data", projectsPath: "/projects", databaseName: "webui.db"}
		_, err := restoreStages(RestoreTarget{Mounts: hostNested, DataDirectory: "/app/data"}, []string{"/volume4/docker/dsm"}, repository, "snap", layout)
		require.ErrorContains(t, err, "contains Arcane's data directory")
	})
}

func TestStagedRestoreStages(t *testing.T) {
	repository := types.RecoveryRestoreRepository{Environment: []string{"RUSTIC_REPOSITORY=/repository"}}
	dataVolume := mobyMount.Mount{Type: mobyMount.TypeVolume, Source: "arcane-data", Target: "/restore"}
	layout := snapshotLayout{dataPath: "/data", projectsPath: "", databaseName: "webui.db", excludedRoots: []string{"old-projects"}}

	t.Run("preserves project roots and restores other nested mounts on their own", func(t *testing.T) {
		mounts := []mobyContainer.MountPoint{
			{Type: mobyMount.TypeVolume, Name: "arcane-data", Destination: "/app/data", RW: true},
			{Type: mobyMount.TypeBind, Source: "/host/projects", Destination: "/app/data/projects", RW: true},
			{Type: mobyMount.TypeBind, Source: "/host/project-data", Destination: "/app/data/projects/demo/data", RW: true},
			{Type: mobyMount.TypeBind, Source: "/host/templates", Destination: "/app/data/templates", RW: true},
			{Type: mobyMount.TypeBind, Source: "/host/templates-sub", Destination: "/app/data/templates/sub", RW: true},
			{Type: mobyMount.TypeBind, Source: "/host/external", Destination: "/srv/projects", RW: true},
		}
		roots := []string{"/app/data/projects", "/app/data/stacks/[x]", "/srv/projects"}
		stages, err := restoreStages(RestoreTarget{Mounts: mounts, DataDirectory: "/app/data"}, roots, repository, "snap", layout)
		require.NoError(t, err)
		require.Equal(t, []types.RecoveryRestoreStage{
			{
				Swap: &types.RecoveryRestoreSwap{
					Directory: "/app/data",
					ID:        "snap",
					Preserve:  []string{rustic.TrustBundleName, "old-projects", "projects", "stacks/[x]", "templates"},
				},
				Target:     types.RecoveryRestoreTarget{Mounts: []mobyMount.Mount{dataVolume}, Path: "/restore/.arcane-snapshot-restore-snap"},
				SnapshotID: "snap",
				SourcePath: "/data",
				Globs: []string{
					"!/" + rustic.TrustBundleName, "!/" + rustic.TrustBundleName + "/**",
					"!/old-projects", "!/old-projects/**", "!/projects", "!/projects/**",
					`!/stacks/\[x\]`, `!/stacks/\[x\]/**`, "!/templates", "!/templates/**",
				},
				Repository: repository,
			},
			{
				Swap: nil,
				Target: types.RecoveryRestoreTarget{
					Mounts: []mobyMount.Mount{
						{Type: mobyMount.TypeBind, Source: "/host/templates", Target: "/restore"},
						{Type: mobyMount.TypeBind, Source: "/host/templates-sub", Target: "/restore/sub"},
					},
					Path: "/restore",
				},
				SnapshotID: "snap",
				SourcePath: "/data/templates",
				Globs:      nil,
				Repository: repository,
			},
		}, stages)
	})
	t.Run("nested mount that contains a project root is refused", func(t *testing.T) {
		mounts := []mobyContainer.MountPoint{
			{Type: mobyMount.TypeVolume, Name: "arcane-data", Destination: "/app/data", RW: true},
			{Type: mobyMount.TypeBind, Source: "/host/stacks", Destination: "/app/data/stacks", RW: true},
		}
		_, err := restoreStages(RestoreTarget{Mounts: mounts, DataDirectory: "/app/data"}, []string{"/app/data/stacks/projects"}, repository, "snap", layout)
		require.ErrorContains(t, err, "/app/data/stacks is a separate mount that contains the projects folder /app/data/stacks/projects")
	})
	t.Run("mount that shows the projects host folder is preserved without its own stage", func(t *testing.T) {
		mounts := []mobyContainer.MountPoint{
			{Type: mobyMount.TypeVolume, Name: "arcane-data", Destination: "/app/data", RW: true},
			{Type: mobyMount.TypeBind, Source: "/opt/stacks", Destination: "/opt/stacks", RW: true},
			{Type: mobyMount.TypeBind, Source: "/opt/stacks", Destination: "/app/data/projects", RW: true},
		}
		stages, err := restoreStages(RestoreTarget{Mounts: mounts, DataDirectory: "/app/data"}, []string{"/opt/stacks"}, repository, "snap", layout)
		require.NoError(t, err)
		require.Len(t, stages, 1)
		require.Equal(t, []string{rustic.TrustBundleName, "old-projects", "projects"}, stages[0].Swap.Preserve)
	})
}

func TestProjectRootsInData(t *testing.T) {
	dataVolume := mobyContainer.MountPoint{Type: mobyMount.TypeVolume, Name: "arcane-data", Destination: "/app/data", RW: true}
	tests := []struct {
		name          string
		errorContains string
		mounts        []mobyContainer.MountPoint
		roots         []string
		expected      []string
	}{
		{
			name:          "main and extra roots inside the data folder",
			errorContains: "",
			mounts:        []mobyContainer.MountPoint{dataVolume},
			roots:         []string{"/app/data/projects", "/app/data/stacks/extra", "/srv/projects"},
			expected:      []string{"projects", "stacks/extra"},
		},
		{
			name:          "root mounted from a host folder inside the data folder",
			errorContains: "",
			mounts: []mobyContainer.MountPoint{
				{Type: mobyMount.TypeBind, Source: "/host/arcane", Destination: "/app/data", RW: true},
				{Type: mobyMount.TypeBind, Source: "/host/arcane/compose", Destination: "/host/path/projects", RW: true},
			},
			roots:    []string{"/host/path/projects"},
			expected: []string{"compose"},
		},
		{
			name:          "mount in the data folder that shows the projects host folder",
			errorContains: "",
			mounts: []mobyContainer.MountPoint{
				dataVolume,
				{Type: mobyMount.TypeBind, Source: "/opt/stacks", Destination: "/opt/stacks", RW: true},
				{Type: mobyMount.TypeBind, Source: "/opt/stacks", Destination: "/app/data/projects", RW: true},
				{Type: mobyMount.TypeBind, Source: "/opt/stacks/traefik/certs", Destination: "/app/data/certs", RW: true},
				{Type: mobyMount.TypeBind, Source: "/opt/logs", Destination: "/app/data/logs", RW: true},
			},
			roots:    []string{"/opt/stacks"},
			expected: []string{"certs", "projects"},
		},
		{
			name:          "mount in the data folder that holds the projects host folder",
			errorContains: "",
			mounts: []mobyContainer.MountPoint{
				dataVolume,
				{Type: mobyMount.TypeBind, Source: "/opt/stacks", Destination: "/opt/stacks", RW: true},
				{Type: mobyMount.TypeBind, Source: "/opt", Destination: "/app/data/opt", RW: true},
			},
			roots:    []string{"/opt/stacks"},
			expected: []string{"opt/stacks"},
		},
		{
			name:          "root at the data folder",
			errorContains: "the projects folder /app/data is Arcane's data folder",
			mounts:        []mobyContainer.MountPoint{dataVolume},
			roots:         []string{"/app/data/projects", "/app/data"},
			expected:      nil,
		},
	}
	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			relatives, err := projectRootsInData(test.mounts, "/app/data", test.roots)
			if test.errorContains != "" {
				require.ErrorIs(t, err, common.ErrValidation)
				require.ErrorContains(t, err, test.errorContains)
				return
			}
			require.NoError(t, err)
			require.Equal(t, test.expected, relatives)
		})
	}
}

func TestProjectRootsInDataFollowsLinks(t *testing.T) {
	data := t.TempDir()
	require.NoError(t, os.Mkdir(filepath.Join(data, "real-projects"), 0o755))
	require.NoError(t, os.Symlink("real-projects", filepath.Join(data, "projects")))
	require.NoError(t, os.Symlink(".", filepath.Join(data, "everything")))

	relatives, err := projectRootsInData(nil, data, []string{filepath.Join(data, "projects")})
	require.NoError(t, err)
	require.Equal(t, []string{"projects", "real-projects"}, relatives)
	_, err = projectRootsInData(nil, data, []string{filepath.Join(data, "everything")})
	require.ErrorIs(t, err, common.ErrValidation)
}

func TestWithoutProjects(t *testing.T) {
	mounts := []mobyContainer.MountPoint{
		{Type: mobyMount.TypeVolume, Name: "arcane-data", Destination: "/app/data", RW: true},
		{Type: mobyMount.TypeBind, Source: "/host/projects", Destination: "/app/data/projects", RW: true},
		{Type: mobyMount.TypeBind, Source: "/host/project-db", Destination: "/app/data/projects/demo/db", RW: true},
		{Type: mobyMount.TypeBind, Source: "/host/templates", Destination: "/app/data/templates", RW: true},
		{Type: mobyMount.TypeBind, Source: "/host/external", Destination: "/srv/projects", RW: true},
		{Type: mobyMount.TypeBind, Source: "/host/external", Destination: "/app/data/legacy", RW: true},
	}
	dataVolume := mobyMount.Mount{Type: mobyMount.TypeVolume, Source: "arcane-data", Target: "/data", ReadOnly: true}
	templates := mobyMount.Mount{Type: mobyMount.TypeBind, Source: "/host/templates", Target: "/data/templates", ReadOnly: true}
	layout, err := withoutProjects(backupSourceLayout{
		dataDirectory: "/app/data",
		databaseName:  "webui.db",
		mounts: []mobyMount.Mount{
			dataVolume,
			{Type: mobyMount.TypeBind, Source: "/host/projects", Target: "/data/projects", ReadOnly: true},
			{Type: mobyMount.TypeBind, Source: "/host/project-db", Target: "/data/projects/demo/db", ReadOnly: true},
			templates,
			{Type: mobyMount.TypeBind, Source: "/host/external", Target: "/data/legacy", ReadOnly: true},
		},
		sources:  []string{snapshotDataPath},
		excludes: []string{".arcane-snapshot-*"},
	}, mounts, []string{"/app/data/projects", "/app/data/a[b]*", "/srv/projects"})
	require.NoError(t, err)
	require.Equal(t, backupSourceLayout{
		dataDirectory:     "/app/data",
		projectsDirectory: "",
		databaseName:      "webui.db",
		projectsPath:      "",
		nestedDataPath:    "",
		mounts:            []mobyMount.Mount{dataVolume, templates},
		sources:           []string{snapshotDataPath},
		excludes:          []string{".arcane-snapshot-*", `a\[b\]\*`, "legacy", "projects"},
		excludedRoots:     []string{"a[b]*", "legacy", "projects"},
	}, layout)

	_, err = withoutProjects(backupSourceLayout{dataDirectory: "/app/data"}, mounts, []string{"/app/data"})
	require.ErrorIs(t, err, common.ErrValidation)
}

func TestSafetySnapshotContainsPath(t *testing.T) {
	safety := systemBackupSafetySnapshot{paths: map[string]struct{}{"demo": {}, "demo/compose.yaml": {}}}
	require.True(t, safetySnapshotContainsPath(safety, ""))
	require.True(t, safetySnapshotContainsPath(safety, "demo"))
	require.True(t, safetySnapshotContainsPath(safety, "demo/compose.yaml"))
	require.False(t, safetySnapshotContainsPath(safety, "other"))
}

func TestArcaneOnlyBackupRefusesProjectFiles(t *testing.T) {
	require.ErrorIs(t, errArcaneOnlyBackup, common.ErrValidation)
	require.EqualError(t, errArcaneOnlyBackup, "this system backup covers Rosetta only; restore project files from the project's backups")
}
