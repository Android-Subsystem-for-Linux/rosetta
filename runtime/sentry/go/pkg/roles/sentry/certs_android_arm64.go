//go:build android && arm64

package sentry

import (
	"bytes"
	"context"
	"fmt"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/boot"
)

// UpdateCACerts 更新本 Sentry 缓存的宿主机 CA 证书束；内核已就绪时同步原子刷新
// 全部启用 dev.asl.ca-certs 容器的 /mnt/asl/run/ssl/ca-certificates.crt。
func (s *Sentry) UpdateCACerts(ctx context.Context, pemData []byte) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	if err := boot.ValidateCACertsPEM(pemData); err != nil {
		return err
	}
	cloned := bytes.Clone(pemData)
	s.mu.Lock()
	if s.stopping {
		s.mu.Unlock()
		return nil
	}
	if !bytes.Equal(s.caCertsPEM, cloned) {
		s.caCertsPEM = cloned
		s.caCertsGen++
	}
	rt := s.runtime
	s.mu.Unlock()
	if rt == nil {
		return nil
	}
	return s.applyLatestCACerts(rt)
}

func (s *Sentry) applyLatestCACerts(rt *boot.Runtime) error {
	s.caCertsApplyMu.Lock()
	defer s.caCertsApplyMu.Unlock()
	for {
		s.mu.Lock()
		if s.stopping {
			s.mu.Unlock()
			return nil
		}
		gen, pemData := s.caCertsGen, s.caCertsPEM
		s.mu.Unlock()
		if gen == s.caCertsAppliedGen || len(pemData) == 0 {
			return nil
		}
		if err := rt.UpdateCACerts(pemData); err != nil {
			return err
		}
		s.caCertsAppliedGen = gen
	}
}

// publishRuntimeWithCACerts catches up any UpdateCACerts calls that arrived
// while build was running, then applies pending network changes and publishes
// runtime under s.mu.
func (s *Sentry) publishRuntimeWithCACerts(runtime *boot.Runtime, appliedGen uint64) error {
	s.caCertsApplyMu.Lock()
	defer s.caCertsApplyMu.Unlock()
	for {
		s.mu.Lock()
		if s.runtime != nil || s.stopping {
			s.mu.Unlock()
			runtime.Close()
			return fmt.Errorf("sentry: 启动竞争")
		}
		if s.caCertsGen == appliedGen {
			if err := s.applyNetworkLocked(runtime); err != nil {
				s.mu.Unlock()
				runtime.Close()
				return err
			}
			s.caCertsAppliedGen = appliedGen
			s.runtime, s.status = runtime, hostedpb.ContainerStatus_CONTAINER_CREATED
			s.mu.Unlock()
			return nil
		}
		nextGen, nextPEM := s.caCertsGen, s.caCertsPEM
		s.mu.Unlock()
		if err := runtime.UpdateCACerts(nextPEM); err != nil {
			runtime.Close()
			return err
		}
		appliedGen = nextGen
	}
}
