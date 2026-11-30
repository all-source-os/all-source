import { cookies } from "next/headers";
import { redirect } from "next/navigation";
import { validateAdminToken } from "@/lib/auth";
import RegionalPricingView from "./pricing-view";

export default async function RegionalPricingPage() {
  const token = (await cookies()).get("admin_token")?.value;
  if (!token) redirect("/login?redirect=%2Fregional-pricing");
  const session = await validateAdminToken(token);
  if (!session.valid) redirect("/login?redirect=%2Fregional-pricing");
  return <RegionalPricingView />;
}
