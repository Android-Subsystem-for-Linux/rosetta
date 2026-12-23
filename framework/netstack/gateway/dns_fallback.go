//go:build (linux || android) && (!android || !cgo)

package gateway

import (
	"context"
	"errors"
	"net"
	"strings"

	"golang.org/x/net/dns/dnsmessage"
	"gvisor.dev/gvisor/pkg/log"
)

// exchangeSystemDNS 在非 Android 宿主测试环境回落到 Go 标准解析器，覆盖 A/AAAA/PTR。
func exchangeSystemDNS(ctx context.Context, _ uint64, _ []byte, question dnsmessage.Question) (dnsExchangeResult, error) {
	answers, rcode := resolveFallback(ctx, question)
	if rcode != dnsmessage.RCodeSuccess {
		return dnsExchangeResult{rcode: rcode}, nil
	}
	reply := dnsmessage.Message{
		Header: dnsmessage.Header{
			Response:           true,
			RecursionDesired:   true,
			RecursionAvailable: true,
			RCode:              dnsmessage.RCodeSuccess,
		},
		Questions: []dnsmessage.Question{question},
		Answers:   answers,
	}
	packed, err := reply.Pack()
	if err != nil {
		return dnsExchangeResult{}, err
	}
	return dnsExchangeResult{wire: packed, rcode: dnsmessage.RCodeSuccess}, nil
}

func resolveFallback(ctx context.Context, question dnsmessage.Question) ([]dnsmessage.Resource, dnsmessage.RCode) {
	name := question.Name.String()
	answer := dnsmessage.ResourceHeader{Name: question.Name, Class: dnsmessage.ClassINET}
	switch question.Type {
	case dnsmessage.TypeA, dnsmessage.TypeAAAA:
		// 一次查询两族地址：名字存在但没有所问地址族时回 NOERROR 空答案；
		// 回 NXDOMAIN 会让 musl 等解析器连另一族的结果也丢弃。
		addresses, err := net.DefaultResolver.LookupNetIP(ctx, "ip", strings.TrimSuffix(name, "."))
		if err != nil {
			return nil, resolveError(name, err)
		}
		var answers []dnsmessage.Resource
		for _, address := range addresses {
			address = address.Unmap()
			switch {
			case question.Type == dnsmessage.TypeA && address.Is4():
				answers = append(answers, dnsmessage.Resource{Header: answer, Body: &dnsmessage.AResource{A: address.As4()}})
			case question.Type == dnsmessage.TypeAAAA && address.Is6():
				answers = append(answers, dnsmessage.Resource{Header: answer, Body: &dnsmessage.AAAAResource{AAAA: address.As16()}})
			}
		}
		return answers, dnsmessage.RCodeSuccess
	case dnsmessage.TypePTR:
		address, ok := reverseAddress(name)
		if !ok {
			return nil, dnsmessage.RCodeNameError
		}
		names, err := net.DefaultResolver.LookupAddr(ctx, address.String())
		if err != nil {
			return nil, resolveError(name, err)
		}
		var answers []dnsmessage.Resource
		for _, host := range names {
			target, err := dnsmessage.NewName(strings.TrimSuffix(host, ".") + ".")
			if err != nil {
				continue
			}
			answers = append(answers, dnsmessage.Resource{Header: answer, Body: &dnsmessage.PTRResource{PTR: target}})
		}
		return answers, dnsmessage.RCodeSuccess
	}
	return nil, dnsmessage.RCodeNotImplemented
}

func resolveError(name string, err error) dnsmessage.RCode {
	var dnsErr *net.DNSError
	if errors.As(err, &dnsErr) && dnsErr.IsNotFound {
		return dnsmessage.RCodeNameError
	}
	log.Debugf("gateway: 解析 %s: %v", name, err)
	return dnsmessage.RCodeServerFailure
}
