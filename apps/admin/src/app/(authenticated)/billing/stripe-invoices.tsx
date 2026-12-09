"use client";

import { Button, Card, CardContent, CardDescription, CardHeader, CardTitle } from "@allsource/ui";
import { useEffect, useState } from "react";

type Invoice = {
  id: string;
  number: string | null;
  customer_name: string | null;
  status: string;
  currency: string;
  total: number;
  created: number;
};
type Page = { data: Invoice[]; has_more: boolean };

export default function StripeInvoices() {
  const [cursors, setCursors] = useState<string[]>([""]);
  const [page, setPage] = useState<Page | null>(null);
  const [loading, setLoading] = useState(true);
  const [failed, setFailed] = useState(false);
  const [retry, setRetry] = useState(0);
  const cursor = cursors[cursors.length - 1] ?? "";

  // biome-ignore lint/correctness/useExhaustiveDependencies: retry triggers a fresh request
  useEffect(() => {
    const controller = new AbortController();
    setLoading(true);
    setFailed(false);
    const query = cursor ? `?starting_after=${encodeURIComponent(cursor)}` : "";
    fetch(`/api/v1/admin/billing/stripe-invoices${query}`, {
      cache: "no-store",
      signal: controller.signal,
    })
      .then(async (response) => {
        if (!response.ok) throw new Error("Stripe invoices unavailable");
        return response.json() as Promise<Page>;
      })
      .then((result) => {
        if (
          !Array.isArray(result.data) ||
          result.data.some(
            (invoice) =>
              typeof invoice.id !== "string" ||
              typeof invoice.currency !== "string" ||
              !Number.isFinite(invoice.total) ||
              !Number.isFinite(invoice.created)
          )
        )
          throw new Error("Stripe invoice data unavailable");
        setPage(result);
        setLoading(false);
      })
      .catch(() => {
        if (!controller.signal.aborted) {
          setPage(null);
          setFailed(true);
          setLoading(false);
        }
      });
    return () => controller.abort();
  }, [cursor, retry]);

  return (
    <Card>
      <CardHeader>
        <CardTitle>Stripe invoices</CardTitle>
        <CardDescription>
          Open an invoice in Stripe to review payment details or issue a refund.
        </CardDescription>
      </CardHeader>
      <CardContent className="space-y-4">
        {loading ? (
          <p className="text-sm text-muted-foreground">Loading Stripe invoices…</p>
        ) : failed ? (
          <div role="alert" className="space-y-2 text-sm text-muted-foreground">
            <p>Stripe invoices are unavailable. Check the Stripe connection and retry.</p>
            <Button variant="outline" onClick={() => setRetry((n) => n + 1)}>
              Retry
            </Button>
          </div>
        ) : page?.data.length ? (
          <div className="overflow-x-auto">
            <table className="w-full min-w-[580px] text-left text-sm">
              <thead>
                <tr className="border-b text-muted-foreground">
                  <th className="p-2">Invoice</th>
                  <th className="p-2">Customer</th>
                  <th className="p-2">Status</th>
                  <th className="p-2">Total</th>
                  <th className="p-2">Date</th>
                </tr>
              </thead>
              <tbody>
                {page.data.map((invoice) => (
                  <tr key={invoice.id} className="border-b">
                    <td className="p-2">
                      <a
                        href={`https://dashboard.stripe.com/invoices/${encodeURIComponent(invoice.id)}`}
                        target="_blank"
                        rel="noreferrer"
                        className="text-primary underline"
                      >
                        {invoice.number || "Open invoice"}
                      </a>
                    </td>
                    <td className="p-2">{invoice.customer_name || "Customer unavailable"}</td>
                    <td className="p-2 capitalize">{invoice.status}</td>
                    <td className="p-2">
                      {["gbp", "eur", "usd"].includes(invoice.currency.toLowerCase())
                        ? new Intl.NumberFormat("en", {
                            style: "currency",
                            currency: invoice.currency.toUpperCase(),
                          }).format(invoice.total / 100)
                        : "View in Stripe"}
                    </td>
                    <td className="p-2">{new Date(invoice.created * 1000).toLocaleDateString()}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        ) : (
          <p className="text-sm text-muted-foreground">No Stripe invoices on this page.</p>
        )}
        <div className="flex gap-2">
          <Button
            variant="outline"
            disabled={loading || cursors.length === 1}
            onClick={() => setCursors((current) => current.slice(0, -1))}
          >
            Previous
          </Button>
          <Button
            variant="outline"
            disabled={loading || !page?.has_more || !page.data.length}
            onClick={() => {
              const last = page?.data.at(-1);
              if (last) setCursors((current) => [...current, last.id]);
            }}
          >
            Next
          </Button>
        </div>
      </CardContent>
    </Card>
  );
}
